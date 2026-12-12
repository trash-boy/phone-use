use crate::{
    browser::BrowserController,
    commands::command_request,
    error::{ApiError, Result},
    identity::{Device, Platform, device_uid, validate_device},
    model::Model,
    relay::{self, Frame, MAX_PAYLOAD},
    services::{Caller, Services},
    tasks::TaskManager,
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{
        FromRequestParts, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use ictl_auth::same as equal;
use ictl_auth::{Auth, Entry, Role, Scope, TokenStore, Verdict};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell, Semaphore, mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The source revision this gateway (and the page served with it) was built from (`ICTL_BUILD_REVISION` at build
/// time; `dev` otherwise)
pub const BUILD: &str = match option_env!("ICTL_BUILD_REVISION") {
    Some(v) => v,
    None => "dev",
};

/// How long a new task waits for commands already running on its session before it is refused
const TASK_ADMISSION_WAIT: Duration = Duration::from_secs(10);
/// Latest task steps and MCP calls a fleet console card shows.
const FLEET_STEPS: usize = 4;
const FLEET_MCP_EVENTS: usize = 6;

pub struct Config {
    pub token: String,
    /// Optional named credentials, alongside CONTROL_ACCESS_TOKEN.
    pub tokens_file: Option<PathBuf>,
    /// Explicit TLS/proxy policy. Never inferred from untrusted forwarding headers.
    pub cookie_secure: bool,
    /// The listening port binds cookies to this gateway.
    pub port: u16,
    pub origins: HashSet<String>,
    pub public_url: Option<reqwest::Url>,
    pub runtime: PathBuf,
    pub web_dist: PathBuf,
    /// `ICTL_DDI_URL`: a mirror of the developer disk image layout the fetch service may reach.
    pub ddi_url: Option<reqwest::Url>,
    /// The Apple ID and WDA signing settings.
    pub apple: crate::apple::AppleConfig,
}
pub struct Gateway {
    pub config: Config,
    pub model: Model,
    auth: Arc<Auth>,
    base_path: String,
    registry: Mutex<Registry>,
    services: Services,
    apple: Arc<crate::apple::Apple>,
    mcp: Arc<crate::mcp::HttpMcpService>,
    pub cancel: CancellationToken,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct SessionSummary {
    pub id: String,
    #[serde(rename = "deviceId")]
    pub device_id: String,
    pub platform: Platform,
    pub state: String,
    pub ready: bool,
    pub busy: bool,
    #[serde(rename = "localAttached")]
    pub local_attached: bool,
}
#[derive(Default)]
struct Registry {
    sessions: HashMap<String, Arc<Session>>,
    owners: HashMap<String, String>,
}
/// A job result. Observations carry their screenshot decoded once.
#[derive(Clone, Debug)]
pub(crate) struct Output {
    pub value: Value,
    pub jpeg: Option<Arc<[u8]>>,
}
impl Output {
    fn value(value: Value) -> Self {
        Self { value, jpeg: None }
    }
}
type JobResult = watch::Sender<Option<Result<Output>>>;
struct CachedCommand {
    fingerprint: String,
    result: JobResult,
    trace: Arc<crate::mcp::CallTrace>,
}
struct SharedRead {
    result: JobResult,
    links: Arc<std::sync::Mutex<Vec<ictl_protocol::TraceContext>>>,
}
#[derive(Default)]
struct Commands {
    cached: HashMap<String, CachedCommand>,
    order: VecDeque<String>,
    used: HashSet<String>,
}
struct Job {
    links: Arc<std::sync::Mutex<Vec<ictl_protocol::TraceContext>>>,
    trace: Arc<crate::mcp::CallTrace>,
    request: JobRequest,
    result: JobResult,
    cancel: CancellationToken,
    queued_at: Instant,
    deadline: Option<ictl_protocol::ActionDeadline>,
    admission: Option<crate::control::Admission>,
}
// Observations remain usable during takeover, even though they need control admission
// because a daemon may unlock before reading. Other control operations are fenced.
fn mcp_changes_device(req: &ictl_protocol::Request) -> bool {
    req.requires_control()
        && !matches!(
            req,
            ictl_protocol::Request::Screenshot { .. }
                | ictl_protocol::Request::ListElements { .. }
                | ictl_protocol::Request::Observe { .. }
                | ictl_protocol::Request::WaitFor { .. }
                | ictl_protocol::Request::WaitForDisappearance { .. }
        )
}

enum JobRequest {
    Command(Value, bool),
    Observe { include_elements: bool },
    Preview,
}
impl JobRequest {
    /// Identical read-only captures share one device call: a second screenshot, observation or
    /// element list queued behind a slow one waits for its result instead of spending its own
    /// action budget in the queue.
    fn shared_key(&self) -> Option<String> {
        match self {
            Self::Command(_, true) => None,
            Self::Command(request, false) => match serde_json::from_value::<ictl_protocol::Request>(request.clone()) {
                Ok(
                    ictl_protocol::Request::Screenshot { .. }
                    | ictl_protocol::Request::Observe { .. }
                    | ictl_protocol::Request::ListElements { .. },
                ) => Some(format!("command:{request}")),
                _ => None,
            },
            Self::Observe { include_elements } => Some(format!("observe:{include_elements}")),
            Self::Preview => Some("preview".into()),
        }
    }
}
struct CapturedScreen {
    revision: u64,
    at: Instant,
    fresh: bool,
    image: Value,
    jpeg: Option<Arc<[u8]>>,
}
pub struct Session {
    pub id: String,
    pub device: Device,
    namespace: String,
    token: String,
    approval_token: String,
    gateway: Weak<Gateway>,
    pub cancel: CancellationToken,
    hello: CancellationToken,
    state: Mutex<String>,
    attached: AtomicBool,
    local_attached: bool,
    pub controller: OnceCell<BrowserController>,
    socket_dir: PathBuf,
    commands: Mutex<Commands>,
    pub(crate) control: crate::control::Control,
    jobs: mpsc::Sender<Job>,
    /// Queued or running shared reads by [`JobRequest::shared_key`].
    shared_reads: Mutex<HashMap<String, SharedRead>>,
    service_calls: Arc<Semaphore>,
    /// `wdaSign` runs for up to minutes: one per session, beside the other service calls.
    sign_calls: Arc<Semaphore>,
    latest_screen: Mutex<Option<CapturedScreen>>,
    preview_lock: Mutex<()>,
    attachments: crate::attachments::Attachments,
    close_lock: Mutex<bool>,
    close_reason: crate::heartbeat::CloseReason,
    mcp: Arc<crate::mcp::HttpMcpService>,
    pub(crate) mcp_activity: crate::mcp_activity::McpActivity,
    pub tasks: TaskManager,
    /// MCP tool calls on this session, for their log lines
    pub(crate) tool_calls: std::sync::Mutex<crate::mcp::ToolCalls>,
    /// The name the device's own hello gave (a HarmonyOS phone's USB descriptor only says "localhost")
    hello_name: std::sync::Mutex<Option<String>>,
}

fn id() -> String {
    Uuid::new_v4().to_string()
}
fn native_error(error: anyhow::Error) -> ApiError {
    if crate::error::recoverable_wda_error(&error.to_string()) {
        return ApiError::unavailable("Device response unavailable; action result is uncertain");
    }
    ApiError::unavailable("Native operation failed; sent actions are not retried")
}
async fn private_dir(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::create_dir_all(path).await?;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await?;
    Ok(())
}
fn reply(status: u16, value: Value) -> Response {
    let mut response = (StatusCode::from_u16(status).unwrap(), Json(value)).into_response();
    response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
    response
}
impl Gateway {
    pub async fn new(config: Config, model: Model) -> anyhow::Result<Arc<Self>> {
        Self::with_auth(config, model, None, String::new()).await
    }
    pub(crate) async fn with_auth(
        mut config: Config,
        model: Model,
        auth: Option<Arc<Auth>>,
        base_path: String,
    ) -> anyhow::Result<Arc<Self>> {
        anyhow::ensure!(!config.token.trim().is_empty(), "CONTROL_ACCESS_TOKEN required");
        anyhow::ensure!(!config.origins.is_empty(), "Exact ALLOWED_ORIGINS required");
        for origin in &config.origins {
            let u = reqwest::Url::parse(origin)?;
            anyhow::ensure!(
                ["http", "https"].contains(&u.scheme()) && u.origin().ascii_serialization() == *origin,
                "Exact ALLOWED_ORIGINS required"
            );
        }
        private_dir(&config.runtime).await?;
        let apple = Arc::new(crate::apple::Apple::new(
            &config.runtime,
            &Services::scope(&config.token),
            std::mem::take(&mut config.apple),
        ));
        let services = Services::new(&config.runtime, &config.token, config.ddi_url.as_ref(), apple.clone())?;
        let auth = if let Some(auth) = auth {
            auth
        } else {
            Arc::new(Auth::from_store(
                config.tokens_file.clone().map(TokenStore::new),
                vec![Entry {
                    name: "CONTROL_ACCESS_TOKEN".into(),
                    role: Role::Owner,
                    token: config.token.clone(),
                    created: 0,
                }],
                Scope { instance: "gateway".into(), id: Services::scope(&config.token), port: config.port },
            )?)
        };
        let cancel = CancellationToken::new();
        Ok(Arc::new_cyclic(|weak| Self {
            config,
            auth,
            base_path,
            model,
            registry: Mutex::new(Registry::default()),
            services,
            apple,
            mcp: crate::mcp::pool_service(weak.clone(), cancel.clone()),
            cancel,
        }))
    }
    pub(crate) async fn get_session(&self, id: &str) -> Option<Arc<Session>> {
        self.registry.lock().await.sessions.get(id).cloned()
    }
    pub(crate) async fn active_sessions(&self) -> Vec<Arc<Session>> {
        let mut sessions: Vec<_> =
            self.registry.lock().await.sessions.values().filter(|s| !s.cancel.is_cancelled()).cloned().collect();
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        sessions
    }
    /// Every connected device for the fleet console (`GET /api/fleet`).
    pub(crate) async fn fleet(&self) -> Value {
        let mut devices = Vec::new();
        for s in self.active_sessions().await {
            devices.push(s.fleet_card().await);
        }
        json!({ "devices": devices })
    }
    /// Start the same natural-language task on several devices at once (`POST /api/fleet/tasks`):
    /// `{"sessions": [...], "instruction": "...", "model"?: "...", "autoConfirm"?: bool}`. Each device's AI runs it on
    /// its own; one device refusing (busy, not ready) doesn't stop the others.
    pub(crate) async fn fleet_tasks(&self, input: Value) -> Result<Value> {
        let fields = input.as_object().ok_or_else(|| ApiError::new(400, "Invalid fleet task request"))?;
        let instruction = input["instruction"].as_str().unwrap_or("").trim().to_owned();
        let ids: Vec<String> = input["sessions"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        if fields.keys().any(|k| !["sessions", "instruction", "model", "autoConfirm"].contains(&k.as_str()))
            || instruction.is_empty()
            || instruction.chars().count() > 4000
            || ids.is_empty()
            || ids.len() > 64
            || ids.len() != input["sessions"].as_array().map_or(0, Vec::len)
            || input.get("autoConfirm").is_some_and(|v| !v.is_boolean())
        {
            return Err(ApiError::new(400, "Invalid fleet task request"));
        }
        let model = self.model.select(input.get("model")).await?;
        let auto_confirm = input["autoConfirm"] == true;
        let sessions = {
            let registry = self.registry.lock().await;
            ids.iter().map(|id| (id.clone(), registry.sessions.get(id).cloned())).collect::<Vec<_>>()
        };
        let starts = sessions.into_iter().map(|(id, session)| {
            let (instruction, model) = (instruction.clone(), model.clone());
            async move {
                let started = async {
                    let s = session
                        .filter(|s| !s.cancel.is_cancelled())
                        .ok_or_else(|| ApiError::new(404, "Session not found"))?;
                    s.ready().await?;
                    s.tasks.start(s.clone(), &instruction, model, Vec::new(), auto_confirm).await
                }
                .await;
                eprintln!(
                    "{} event=fleet_task session={id} ok={}{}",
                    chrono::Utc::now().to_rfc3339(),
                    started.is_ok(),
                    started.as_ref().err().map(|e| format!(" error={:?}", e.message)).unwrap_or_default()
                );
                match started {
                    Ok(task) => json!({"session": id, "ok": true, "task": task}),
                    Err(e) => json!({"session": id, "ok": false, "status": e.status, "error": e.message}),
                }
            }
        });
        Ok(json!({ "results": futures_util::future::join_all(starts).await }))
    }
    pub(crate) async fn list_sessions(&self) -> Vec<SessionSummary> {
        let sessions = self.active_sessions().await;
        let mut list = Vec::with_capacity(sessions.len());
        for s in sessions {
            list.push(s.summary().await);
        }
        list
    }
    #[cfg(test)]
    pub(crate) async fn create_test_android_session(
        self: &Arc<Self>,
        serial: &str,
    ) -> (Arc<Session>, String, mpsc::Receiver<Frame>) {
        self.create_test_session(Platform::Android, serial).await
    }
    #[cfg(test)]
    pub(crate) async fn create_test_session(
        self: &Arc<Self>,
        platform: Platform,
        serial: &str,
    ) -> (Arc<Session>, String, mpsc::Receiver<Frame>) {
        let device = Device {
            serial_number: serial.to_owned(),
            platform,
            vendor_id: 0x18d1,
            product_id: 0x4ee7,
            product_name: Some(format!("Test Android {serial}")),
        };
        let session = self.create_session(device).await.expect("test session");
        session.hello.cancel();
        let (outbound, rx) = mpsc::channel::<Frame>(64);
        let controller = BrowserController::new(platform, serial.to_owned(), outbound, session.cancel.clone());
        controller.set_control_fence(session.control.fence());
        controller
            .handle_event(&Frame::json(relay::EVENT, 0, &json!({"deviceId":serial,"event":{"type":"ready"}})))
            .unwrap();
        session.controller.set(controller).ok().expect("set controller");
        *session.state.lock().await = "connected".into();
        let token = session.token.clone();
        (session, token, rx)
    }
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new().fallback(handle).with_state(self.clone())
    }
    pub(crate) async fn create_session(self: &Arc<Self>, device: Device) -> Result<Arc<Session>> {
        self.create_session_with_source(device, false).await
    }
    async fn create_session_with_source(
        self: &Arc<Self>,
        device: Device,
        local_attached: bool,
    ) -> Result<Arc<Session>> {
        let mut registry = self.registry.lock().await;
        if self.cancel.is_cancelled() {
            return Err(ApiError::new(503, "Gateway closing"));
        }
        if registry.sessions.len() >= 32 {
            return Err(ApiError::new(429, "Session limit reached"));
        }
        // One live session per physical device.
        let platform = match device.platform {
            Platform::Ios => "ios",
            Platform::Android => "android",
            Platform::Harmony => "harmony",
        };
        let namespace = format!("{platform}-{}", hex::encode(Sha256::digest(device.serial_number.as_bytes())));
        if registry.owners.contains_key(&namespace) {
            return Err(ApiError::new(409, "Device already has an active session"));
        }
        let token = ictl_auth::new_token().map_err(|_| ApiError::unavailable("Could not issue credentials"))?;
        let approval_token =
            ictl_auth::new_token().map_err(|_| ApiError::unavailable("Could not issue credentials"))?;
        let sid = id();
        let socket_dir = std::env::temp_dir().join(format!("ictl-{}", &Uuid::new_v4().simple().to_string()[..12]));
        tokio::fs::create_dir(&socket_dir)
            .await
            .map_err(|_| ApiError::unavailable("Could not create control directory"))?;
        private_dir(&socket_dir).await.map_err(|_| ApiError::unavailable("Could not secure control directory"))?;
        let (jobs, receiver) = mpsc::channel(256);
        let session_cancel = self.cancel.child_token();
        let control = crate::control::Control::default();
        let session = Arc::new_cyclic(|weak| Session {
            id: sid.clone(),
            device,
            namespace: namespace.clone(),
            token,
            approval_token,
            gateway: Arc::downgrade(self),
            cancel: session_cancel.clone(),
            hello: CancellationToken::new(),
            state: Mutex::new("waiting_for_relay".into()),
            attached: AtomicBool::new(false),
            local_attached,
            controller: OnceCell::new(),
            attachments: crate::attachments::Attachments::new(socket_dir.clone()),
            socket_dir,
            commands: Mutex::new(Commands::default()),
            control: control.clone(),
            jobs,
            shared_reads: Mutex::new(HashMap::new()),
            service_calls: Services::limiter(),
            sign_calls: Arc::new(Semaphore::new(1)),
            latest_screen: Mutex::new(None),
            preview_lock: Mutex::new(()),
            close_lock: Mutex::new(false),
            close_reason: crate::heartbeat::CloseReason::default(),
            mcp: crate::mcp::session_service(weak.clone(), session_cancel),
            mcp_activity: crate::mcp_activity::McpActivity::new(control.clone()),
            tasks: TaskManager::new(),
            tool_calls: Default::default(),
            hello_name: Default::default(),
        });
        registry.owners.insert(namespace, sid.clone());
        registry.sessions.insert(sid, session.clone());
        tokio::spawn(session.clone().work(receiver));
        let waiting = session.clone();
        tokio::spawn(async move {
            tokio::select! {_=waiting.cancel.cancelled()=>{},_=waiting.hello.cancelled()=>return,_=tokio::time::sleep(Duration::from_secs(300))=>{}}
            let reason = if waiting.cancel.is_cancelled() { "cancel" } else { "hello_timeout" };
            waiting.close_with_reason(reason).await;
        });
        Ok(session)
    }
    /// Attach a trusted local executor. No network authentication or registration is involved.
    /// Both directions carry the same encoded relay frames as the WebSocket transport.
    pub async fn attach(self: &Arc<Self>, identity: Value) -> anyhow::Result<crate::embedded::Attachment> {
        let device = validate_device(&identity)?;
        let session = self.create_session_with_source(device, true).await?;
        session.attached.store(true, Ordering::SeqCst);
        let (outbound, mut frames) = mpsc::channel::<Frame>(64);
        let (to_backend, from_gateway) = mpsc::channel(64);
        let (to_gateway, mut from_backend) = mpsc::channel::<Vec<u8>>(64);
        let attached = session.clone();
        let cancel = session.cancel.clone();
        tokio::spawn(async move {
            let transport = async {
                let mut hello = false;
                loop {
                    tokio::select! {
                        biased;
                        _ = attached.cancel.cancelled() => return Ok::<_, anyhow::Error>(()),
                        bytes = from_backend.recv() => {
                            let Some(bytes) = bytes else { return Ok(()) };
                            let frame = Frame::decode(&bytes)?;
                            if hello { attached.receive_frame(frame, outbound.clone()).await?; }
                            else { attached.hello(frame, outbound.clone()).await?; hello = true; }
                        }
                        frame = frames.recv() => {
                            let Some(frame) = frame else { return Ok(()) };
                            let bytes = frame.encode()?;
                            tokio::select! {
                                _ = attached.cancel.cancelled() => return Ok(()),
                                sent = to_backend.send(bytes) => { sent.map_err(|_| anyhow::anyhow!("Relay closed"))?; }
                            }
                        }
                    }
                }
            };
            let _ = transport.await;
            attached.close_with_reason("local_detach").await;
        });
        Ok(crate::embedded::Attachment { session, cancel, to_gateway, from_gateway })
    }
    pub async fn close(&self) {
        let sessions: Vec<_> = self.registry.lock().await.sessions.values().cloned().collect();
        for session in &sessions {
            session.close_reason.record("server_shutdown");
        }
        self.cancel.cancel();
        futures_util::future::join_all(sessions.iter().map(|s| s.close_with_reason("server_shutdown"))).await;
    }
}
impl Session {
    pub async fn close(&self) {
        self.close_with_reason("unattributed").await;
    }
    pub async fn close_with_reason(&self, reason: &'static str) {
        self.close_reason.record(reason);
        self.control.close();
        self.cancel.cancel();
        let mut done = self.close_lock.lock().await;
        if *done {
            return;
        }
        eprintln!(
            "{} event=session_close_requested session={} namespace={} reason={}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            self.namespace,
            self.close_reason.get()
        );
        *self.state.lock().await = "closed".into();
        self.mcp_activity.close().await;
        self.tasks.disconnect().await;
        if let Some(controller) = self.controller.get() {
            controller.close().await;
        }
        let _ = tokio::fs::remove_dir_all(&self.socket_dir).await;
        if let Some(g) = self.gateway.upgrade() {
            g.model.close_session(&self.id);
            let mut registry = g.registry.lock().await;
            registry.sessions.remove(&self.id);
            registry.owners.remove(&self.namespace);
        }
        self.commands.lock().await.cached.clear();
        *self.latest_screen.lock().await = None;
        *done = true;
    }
    /// The browser executor once it reports the device ready (up to 30 s).
    pub async fn ready(&self) -> Result<&BrowserController> {
        if self.cancel.is_cancelled() {
            return Err(ApiError::new(410, "Session closed"));
        }
        let controller = self.controller.get().ok_or_else(|| ApiError::new(409, "Device relay is not connected"))?;
        let mut states = controller.subscribe();
        let probe = async {
            loop {
                {
                    let state = states.borrow_and_update();
                    if state.accepting() && (self.device.platform != Platform::Ios || state.was_ready) {
                        return Ok(controller);
                    }
                    if state.state == "failed" || state.state == "closed" {
                        return Err(ApiError::unavailable("Device control is not ready"));
                    }
                }
                if states.changed().await.is_err() {
                    return Err(ApiError::unavailable("Device control is not ready"));
                }
            }
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(ApiError::new(410, "Session closed")),
            result = tokio::time::timeout(Duration::from_secs(30), probe) => {
                result.unwrap_or_else(|_| Err(ApiError::unavailable("Device control is not ready")))
            }
        }
    }
    async fn wait_result(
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
    async fn enqueue(&self, mut job: Job) -> Result<(JobResult, Option<crate::control::Admission>)> {
        let Some(key) = job.request.shared_key() else {
            let result = job.result.clone();
            self.jobs.try_send(job).map_err(|_| ApiError::new(429, "Command queue full"))?;
            return Ok((result, None));
        };
        if job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
            return Err(ApiError::new(409, "Read admission revoked"));
        }
        let waiter_admission = job.admission.take();
        let mut shared = self.shared_reads.lock().await;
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
            return Ok((existing.result.clone(), waiter_admission));
        }
        // A shared read outlives any one waiter's cancellation; each waiter still stops waiting on its own.
        job.cancel = self.cancel.clone();
        let result = job.result.clone();
        let links = job.links.clone();
        links.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(job.trace.context.clone());
        self.jobs.try_send(job).map_err(|_| ApiError::new(429, "Command queue full"))?;
        shared.insert(key, SharedRead { result: result.clone(), links });
        Ok((result, waiter_admission))
    }
    pub async fn run_command(&self, input: Value, cancel: CancellationToken) -> Result<Value> {
        self.run_command_at(
            input,
            cancel,
            Instant::now(),
            ictl_protocol::ActionDeadline::admit().map_err(|_| ApiError::unavailable("Action clock unavailable"))?,
        )
        .await
    }
    async fn run_command_at(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: ictl_protocol::ActionDeadline,
    ) -> Result<Value> {
        self.run_command_admitted(input, cancel, entered, deadline, None, false).await
    }
    pub(crate) async fn run_task_command(
        &self,
        input: Value,
        cancel: CancellationToken,
        lease: &crate::control::TaskLease,
    ) -> Result<Value> {
        let entered = Instant::now();
        let deadline =
            ictl_protocol::ActionDeadline::admit().map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.run_command_admitted(input, cancel, entered, deadline, Some(lease), false).await
    }
    #[cfg(test)]
    pub(crate) fn approval_token_for_test(&self) -> &str {
        &self.approval_token
    }
    pub(crate) fn control_lease(&self) -> Option<ictl_execution_core::control::ControlLease> {
        self.control.fence().lease(ictl_execution_core::control::Owner::Actor).ok()
    }
    fn manual_admission(&self) -> Result<crate::control::Admission> {
        self.control.manual().inspect_err(|_| {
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
        self.control.task_after(TASK_ADMISSION_WAIT).await.inspect_err(|_| {
            eprintln!(
                "{} event=control_rejected session={} namespace={} category=control_busy stage=task_admission",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace
            );
        })
    }
    async fn run_command_admitted(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: ictl_protocol::ActionDeadline,
        task: Option<&crate::control::TaskLease>,
        human_authorized: bool,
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
        let request = command_request(input["tool"].as_str().unwrap_or(""), input.get("args").unwrap_or(&json!({})))?;
        if self.device.platform == Platform::Ios && request["op"] == "press_button" && request["button"] == "back" {
            return Err(ApiError::new(400, "Back is supported on Android only"));
        }
        let typed: ictl_protocol::Request =
            serde_json::from_value(request.clone()).map_err(|_| ApiError::new(400, "Invalid command"))?;
        if mcp_changes_device(&typed)
            && !human_authorized
            && self.control.fence().snapshot().phase == ictl_execution_core::control::ControlPhase::HumanOwned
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
            if commands.used.contains(request_id) {
                return Err(ApiError::new(409, "requestId result expired; command cannot be replayed"));
            }
            if commands.used.len() >= 10000 {
                return Err(ApiError::new(429, "Session command-ID limit reached"));
            }
            if commands.cached.len() >= 256 {
                let expired = commands
                    .order
                    .iter()
                    .find(|key| commands.cached.get(*key).is_some_and(|v| v.result.borrow().is_some()))
                    .cloned()
                    .ok_or_else(|| ApiError::new(429, "Command queue full"))?;
                commands.cached.remove(&expired);
                commands.order.retain(|k| k != &expired);
            }
            let admission = if let Some(task) = task {
                Some(self.control.task_job(task)?)
            } else if typed.requires_control() {
                Some(self.control.manual_for(!human_authorized)?)
            } else {
                None
            };
            let (sender, waiter_admission) = self
                .enqueue(Job {
                    links: Default::default(),
                    trace: trace.clone(),
                    request: JobRequest::Command(request, false),
                    result: watch::channel(None).0,
                    cancel: cancel.clone(),
                    queued_at: entered,
                    deadline,
                    admission,
                })
                .await?;
            let receiver = sender.subscribe();
            commands.used.insert(request_id.to_owned());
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
    pub(crate) async fn summary(&self) -> SessionSummary {
        let session_state = self.state.lock().await.clone();
        let device = self.controller.get().map(BrowserController::state);
        // Once the browser is attached, the device's own progress is the interesting state.
        let state = match &device {
            Some(device) if session_state == "connected" => device.state.clone(),
            _ => session_state,
        };
        SessionSummary {
            id: self.id.clone(),
            device_id: self.device.serial_number.clone(),
            platform: self.device.platform,
            state,
            ready: !self.cancel.is_cancelled() && device.as_ref().is_some_and(|d| d.ready()),
            busy: self.control.task_owned() || device.is_some_and(|d| d.busy),
            local_attached: self.local_attached,
        }
    }
    /// Execute a validated MCP request through the same admission, job queue, MJPEG pause,
    /// and preview cache lifecycle as manual/browser control.
    pub(crate) async fn execute_mcp_request(
        &self,
        req: &ictl_protocol::Request,
        cancel: CancellationToken,
    ) -> Result<ictl_protocol::Response> {
        if mcp_changes_device(req)
            && let Some(message) = self.mcp_activity.action_blocked().await
        {
            return Ok(ictl_protocol::Response::error(message)
                .with_failure(ictl_protocol::Delivery::NotSent, ictl_protocol::FailureStage::Preflight));
        }
        let entered = Instant::now();
        let deadline = req
            .requires_control()
            .then(ictl_protocol::ActionDeadline::admit)
            .transpose()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        let admission = if req.requires_control() { Some(self.control.manual_for(true)?) } else { None };
        if mcp_changes_device(req)
            && crate::mcp::CALL_CONTROL
                .try_with(|lease| lease.as_ref().is_none_or(|lease| lease.check().is_err()))
                .unwrap_or(false)
        {
            return Ok(ictl_protocol::Response::error("MCP call control generation revoked; input not sent")
                .with_failure(ictl_protocol::Delivery::NotSent, ictl_protocol::FailureStage::Preflight));
        }
        let mut fresh_request = req.clone();
        if self.mcp_activity.needs_reobserve().await
            && let ictl_protocol::Request::ListElements { max_age_ms, .. } = &mut fresh_request
        {
            *max_age_ms = 0;
        }
        let request_value =
            serde_json::to_value(&fresh_request).map_err(|_| ApiError::new(400, "Invalid MCP request"))?;
        let (sender, _admission) = self
            .enqueue(Job {
                links: Default::default(),
                trace: crate::mcp::CallTrace::capture(),
                request: JobRequest::Command(request_value, true),
                result: watch::channel(None).0,
                cancel: cancel.clone(),
                queued_at: entered,
                deadline,
                admission,
            })
            .await?;
        let receiver = sender.subscribe();
        let output = self.wait_result(receiver, cancel).await?;
        let resp: ictl_protocol::Response = serde_json::from_value(output.value.clone())
            .map_err(|_| ApiError::unavailable("Invalid device response"))?;
        if matches!(req, ictl_protocol::Request::Screenshot { region: None })
            && let ictl_protocol::Response::Image { jpeg_base64, caption, .. } = &resp
        {
            let mut preview = json!({
                "imageBase64": jpeg_base64,
                "caption": caption,
                "coordinateMapping": coordinate_mapping(&output.value),
                "elementsText": "",
                "deviceId": self.device.serial_number,
                "capturedAt": chrono::Utc::now().to_rfc3339(),
            });
            let jpeg = crate::model::decode_image(&preview);
            preview.as_object_mut().unwrap().remove("elementsError");
            self.cache_screen(preview, jpeg).await;
        }
        Ok(resp)
    }
    pub async fn screen(&self, cancel: CancellationToken) -> Result<Value> {
        let entered = Instant::now();
        let deadline =
            ictl_protocol::ActionDeadline::admit().map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.screen_admitted(cancel, None, entered, deadline, true).await.map(|output| output.value)
    }
    pub(crate) async fn task_screen(
        &self,
        cancel: CancellationToken,
        lease: &crate::control::TaskLease,
        include_elements: bool,
    ) -> Result<Output> {
        let entered = Instant::now();
        let deadline =
            ictl_protocol::ActionDeadline::admit().map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.screen_admitted(cancel, Some(lease), entered, deadline, include_elements).await
    }
    async fn screen_admitted(
        &self,
        cancel: CancellationToken,
        task: Option<&crate::control::TaskLease>,
        queued_at: Instant,
        deadline: ictl_protocol::ActionDeadline,
        include_elements: bool,
    ) -> Result<Output> {
        let admission = Some(match task {
            Some(task) => self.control.task_read(task)?,
            None => self.manual_admission()?,
        });
        let (sender, _admission) = self
            .enqueue(Job {
                links: Default::default(),
                trace: crate::mcp::CallTrace::capture(),
                request: JobRequest::Observe { include_elements },
                result: watch::channel(None).0,
                cancel: cancel.clone(),
                queued_at,
                deadline: Some(deadline),
                admission,
            })
            .await?;
        let receiver = sender.subscribe();
        self.wait_result(receiver, cancel).await
    }
    // During a task, display its latest real observation without touching the device.
    // Null means the first task observation has not arrived yet.
    pub async fn preview(&self) -> Result<Value> {
        let entered = Instant::now();
        let deadline =
            ictl_protocol::ActionDeadline::admit().map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.preview_at(entered, deadline).await
    }
    async fn preview_at(&self, queued_at: Instant, deadline: ictl_protocol::ActionDeadline) -> Result<Value> {
        if self.control.task_owned() {
            return Ok(self.cached_preview().await);
        }
        let _guard = self.preview_lock.lock().await;
        if self.control.task_owned() {
            return Ok(self.cached_preview().await);
        }
        if let Some(frame) = self.latest_screen.lock().await.as_ref()
            && frame.fresh
            && frame.at.elapsed() < Duration::from_millis(250)
        {
            return Ok(frame.image.clone());
        }
        let admission = match self.manual_admission() {
            Ok(admission) => Some(admission),
            Err(error) if error.status == 409 => return Ok(self.cached_preview().await),
            Err(error) => return Err(error),
        };
        let (sender, _admission) = self
            .enqueue(Job {
                links: Default::default(),
                trace: crate::mcp::CallTrace::capture(),
                request: JobRequest::Preview,
                result: watch::channel(None).0,
                cancel: self.cancel.clone(),
                queued_at,
                deadline: Some(deadline),
                admission,
            })
            .await?;
        let receiver = sender.subscribe();
        self.wait_result(receiver, self.cancel.clone()).await.map(|output| output.value)
    }
    /// The latest captured frame's image bytes, capturing first under the same
    /// rules as the JSON preview (never during a task, which reuses its frames).
    async fn screen_bytes(&self, queued_at: Instant, deadline: ictl_protocol::ActionDeadline) -> Result<Arc<[u8]>> {
        self.preview_at(queued_at, deadline).await?;
        self.latest_screen
            .lock()
            .await
            .as_ref()
            .and_then(|frame| frame.jpeg.clone())
            .ok_or_else(|| ApiError::new(404, "No captured screen"))
    }
    async fn cached_preview(&self) -> Value {
        self.latest_screen
            .lock()
            .await
            .as_ref()
            .map(|s| {
                let mut image = s.image.clone();
                image["frameAgeMs"] = json!(s.at.elapsed().as_millis() as u64);
                image["frameRevision"] = json!(s.revision);
                image["frameFresh"] = json!(s.fresh);
                image
            })
            .unwrap_or(Value::Null)
    }
    async fn work(self: Arc<Self>, mut jobs: mpsc::Receiver<Job>) {
        loop {
            let job = tokio::select! {biased;_=self.cancel.cancelled()=>break,job=jobs.recv()=>match job{Some(j)=>j,None=>break}};
            let typed = match &job.request {
                JobRequest::Command(v, _) => serde_json::from_value::<ictl_protocol::Request>(v.clone()).ok(),
                _ => None,
            };
            let queue_ms = job.queued_at.elapsed().as_millis() as u64;
            let mut result =
                if job.cancel.is_cancelled() || job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
                    Err(ApiError::new(409, "Request cancelled; sent action is not retried").with_execution(
                        ictl_protocol::ExecutionError::new(
                            ictl_protocol::ErrorCode::Cancelled,
                            ictl_protocol::Delivery::NotSent,
                            ictl_protocol::FailureStage::Preflight,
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
                    && let Ok(response) = serde_json::from_value::<ictl_protocol::Response>(value.clone())
                {
                    let facts = ictl_protocol::ExecutionResponse::new(response, &request, job.trace.context.clone());
                    value["delivery"] = json!(facts.delivery);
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
                    error.with_execution(ictl_protocol::ExecutionError::legacy_error_adapter(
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
                ictl_protocol::ExecutionError::new(
                    ictl_protocol::ErrorCode::DeviceDisconnected,
                    ictl_protocol::Delivery::NotSent,
                    ictl_protocol::FailureStage::Preflight,
                    job.trace.context.clone(),
                ),
            ))));
        }
        self.shared_reads.lock().await.clear();
    }
    fn check_deadline(
        &self,
        deadline: Option<ictl_protocol::ActionDeadline>,
        entered: Instant,
        stage: &str,
    ) -> Result<()> {
        if deadline.is_some_and(|deadline| {
            entered.elapsed() >= ictl_protocol::ACTION_LIFETIME || deadline.expired().unwrap_or(true)
        }) {
            eprintln!(
                "{} event=action_rejected session={} namespace={} category=expired stage={stage} queue_age_ms={} budget_ms=30000",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace,
                entered.elapsed().as_millis()
            );
            return Err(ApiError::new(409, "Action expired before dispatch; request was not sent").with_execution(
                ictl_protocol::ExecutionError::new(
                    ictl_protocol::ErrorCode::DeadlineExceeded,
                    ictl_protocol::Delivery::NotSent,
                    ictl_protocol::FailureStage::Preflight,
                    crate::mcp::CallTrace::capture().context.clone(),
                ),
            ));
        }
        Ok(())
    }
    #[cfg(test)]
    async fn execute(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<ictl_protocol::ActionDeadline>,
        entered: Instant,
    ) -> Result<Output> {
        let lease = self
            .control
            .fence()
            .lease(if self.control.fence().snapshot().phase == ictl_execution_core::control::ControlPhase::HumanOwned {
                ictl_execution_core::control::Owner::Human
            } else {
                ictl_execution_core::control::Owner::Actor
            })
            .ok();
        self.execute_bound(request, cancel, deadline, entered, lease).await
    }
    async fn execute_bound(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<ictl_protocol::ActionDeadline>,
        entered: Instant,
        lease: Option<ictl_execution_core::control::ControlLease>,
    ) -> Result<Output> {
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let typed = match &request {
            JobRequest::Command(value, _) => serde_json::from_value::<ictl_protocol::Request>(value.clone()).ok(),
            _ => None,
        };
        let changes = typed.as_ref().is_some_and(mcp_changes_device);
        let lease = lease.filter(|_| typed.as_ref().is_none_or(ictl_protocol::Request::requires_control));
        let flight = match lease.as_ref().filter(|_| changes) {
            Some(lease) => self.control.fence().start(lease).ok(),
            None => None,
        };
        if changes && flight.is_none() {
            if matches!(request, JobRequest::Command(_, false)) {
                return Err(ApiError::new(409, "Control unavailable; take a fresh observation before input; reconcile if executor stop or contact release is unknown").with_execution(ictl_protocol::ExecutionError::new(
                    ictl_protocol::ErrorCode::OperationNeedsReconciliation,
                    ictl_protocol::Delivery::NotSent,
                    ictl_protocol::FailureStage::Preflight,
                    crate::mcp::CallTrace::capture().context.clone(),
                )));
            }
            return Ok(Output::value(
                serde_json::to_value(
                    ictl_protocol::Response::error("Stale or unavailable control fence; input not sent")
                        .with_failure(ictl_protocol::Delivery::NotSent, ictl_protocol::FailureStage::Preflight),
                )
                .unwrap(),
            ));
        }
        let cached_preview = matches!(&request, JobRequest::Preview) && self.control.task_owned();
        let observation = self.control.fence().observation();
        let result = self.execute_inner(request, cancel, deadline, entered, lease).await;
        if let Some(flight) = flight
            && let Ok(output) = &result
            && let Some(typed) = &typed
            && let Ok(response) = serde_json::from_value::<ictl_protocol::Response>(output.value.clone())
        {
            let (delivery, release) = ictl_execution_core::control::response_facts(typed, &response);
            flight.finish(delivery, release);
        }
        let fresh = typed.as_ref().is_none_or(|req| {
            matches!(
                req,
                ictl_protocol::Request::Screenshot { .. }
                    | ictl_protocol::Request::Observe { .. }
                    | ictl_protocol::Request::ListElements { max_age_ms: 0, .. }
            )
        });
        let success = result.as_ref().is_ok_and(|out| match typed.as_ref() {
            Some(ictl_protocol::Request::Screenshot { .. }) => {
                out.value["kind"] == "image" && out.value["jpeg_base64"].as_str().is_some_and(|image| !image.is_empty())
            }
            Some(ictl_protocol::Request::Observe { .. }) => out.value["text"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|value| {
                    value["deviceId"] == self.device.serial_number
                        && value["imageBase64"].as_str().is_some_and(|image| !image.is_empty())
                }),
            Some(_) => out.value["kind"] == "text",
            None => {
                out.value["deviceId"] == self.device.serial_number
                    && out.value["imageBase64"].as_str().is_some_and(|image| !image.is_empty())
            }
        });
        if !changes && fresh && success && !cached_preview {
            observation.observed();
        }
        result
    }
    async fn execute_inner(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<ictl_protocol::ActionDeadline>,
        entered: Instant,
        input_lease: Option<ictl_execution_core::control::ControlLease>,
    ) -> Result<Output> {
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let observe = matches!(request, JobRequest::Observe { .. });
        let include_elements = matches!(request, JobRequest::Observe { include_elements: true });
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
        let changes = matches!(&request, JobRequest::Command(value, _) if
            serde_json::from_value::<ictl_protocol::Request>(value.clone()).is_ok_and(|req| mcp_changes_device(&req)));
        let input_lease = if !changes
            && self.control.fence().snapshot().phase != ictl_execution_core::control::ControlPhase::ActorOwned
        {
            None
        } else {
            input_lease
        };
        let native = |r| {
            controller.request_with_fence(
                r,
                Duration::from_secs(45),
                cancel.clone(),
                deadline,
                input_lease.clone(),
                input_lease.is_none(),
            )
        };
        if let JobRequest::Command(request, mcp) = request {
            if mcp
                && serde_json::from_value::<ictl_protocol::Request>(request.clone())
                    .is_ok_and(|r| mcp_changes_device(&r))
                && let Some(message) = self.mcp_activity.action_blocked().await
            {
                return Ok(Output::value(
                    serde_json::to_value(
                        ictl_protocol::Response::error(message)
                            .with_failure(ictl_protocol::Delivery::NotSent, ictl_protocol::FailureStage::Preflight),
                    )
                    .unwrap(),
                ));
            }
            if let Some(frame) = self.latest_screen.lock().await.as_mut() {
                frame.fresh = false;
            }
            let mut result = native(request.clone()).await.map_err(native_error)?;
            if self.device.platform == Platform::Ios && request["op"] == "type_text" {
                crate::error::normalize_legacy_typing_failure(&mut result);
            }
            return Ok(Output::value(result));
        }
        let capture = Instant::now();
        let mut result = if observe {
            let response = native(json!({"op":"observe","limit":if include_elements { 80 } else { 0 },"snapshot_timeout_ms":if include_elements { 1000 } else { 0 }}))
                .await
                .map_err(|_| ApiError::unavailable("WDA observation unavailable"))?;
            if response["kind"] != "text" {
                if crate::error::recoverable_wda_error(response["message"].as_str().unwrap_or("")) {
                    return Err(ApiError::unavailable("WDA observation unavailable"));
                }
                return Err(ApiError::unavailable("Observation unavailable"));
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
        self.cache_screen(preview, jpeg.clone()).await;
        Ok(Output { value: result, jpeg })
    }
    async fn cache_screen(&self, image: Value, jpeg: Option<Arc<[u8]>>) {
        let mut cached = self.latest_screen.lock().await;
        let revision = cached.as_ref().map_or(1, |f| f.revision + 1);
        *cached = Some(CapturedScreen { revision, at: Instant::now(), fresh: true, image, jpeg });
    }

    /// One device for the fleet console: identity, state, the task with only its latest steps, pending MCP takeover
    /// and recent MCP calls, and whether a captured frame exists (read with `frame.jpg`, never captured for it).
    async fn fleet_card(&self) -> Value {
        let summary = self.summary().await;
        let mut task = self.tasks.snapshot().await;
        if let Some(steps) = task.get_mut("steps").and_then(Value::as_array_mut) {
            let keep = steps.len().saturating_sub(FLEET_STEPS);
            steps.drain(..keep);
            for step in steps.iter_mut() {
                // results can be long (element lists, page text): the card shows the action and its reason
                if let Some(step) = step.as_object_mut() {
                    step.remove("result");
                    step.remove("timings");
                }
            }
        }
        let mut mcp = self.mcp_activity.snapshot().await;
        if let Some(events) = mcp.get_mut("events").and_then(Value::as_array_mut) {
            let keep = events.len().saturating_sub(FLEET_MCP_EVENTS);
            events.drain(..keep);
        }
        let frame = self.latest_screen.lock().await.as_ref().and_then(|f| f.jpeg.as_ref().map(|_| (f.at, f.revision)));
        json!({
            "id": self.id,
            "deviceId": self.device.serial_number,
            "localAttached": self.local_attached,
            "platform": self.device.platform,
            "productName": self.product_name(),
            "state": summary.state,
            "ready": summary.ready,
            "busy": summary.busy,
            "task": task,
            "mcpActivity": mcp,
            "frameAgeMs": frame.map(|(at, _)| at.elapsed().as_millis() as u64),
            "frameRevision": frame.map(|(_, revision)| revision),
        })
    }
    /// The device's name: from its hello when that named it, else from its USB descriptor.
    pub fn product_name(&self) -> Option<String> {
        self.hello_name.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| self.device.product_name.clone())
    }
    /// The latest captured frame, without asking the phone for a new one.
    async fn cached_frame(&self) -> Option<Arc<[u8]>> {
        self.latest_screen.lock().await.as_ref().and_then(|f| f.jpeg.clone())
    }
    async fn snapshot(&self) -> Value {
        let device = match self.controller.get() {
            Some(c) => c.snapshot(),
            None => {
                json!({"ready":false,"daemon":null,"setup":{"state":"idle","transcript":"","exitCode":null},"device":null})
            }
        };
        json!({
            "id": self.id,
            "deviceId": self.device.serial_number,
            "localAttached": self.local_attached,
            "platform": self.device.platform,
            "productName": self.product_name(),
            "state": *self.state.lock().await,
            "ready": device["ready"],
            "daemon": device["daemon"],
            "health": device["health"],
            "setup": device["setup"],
            "device": device["device"],
            "task": self.tasks.snapshot().await,
            "conversation": self.tasks.conversation().await,
            "mcpActivity": self.mcp_activity.snapshot().await
        })
    }
    pub(crate) async fn hello(self: &Arc<Self>, frame: Frame, outbound: mpsc::Sender<Frame>) -> anyhow::Result<()> {
        anyhow::ensure!(frame.kind == relay::HELLO, "DeviceHello required first");
        let hello_json: Value = serde_json::from_slice(&frame.payload)?;
        let device = validate_device(&hello_json)?;
        anyhow::ensure!(
            device.serial_number == self.device.serial_number
                && device.product_id == self.device.product_id
                && device.vendor_id == self.device.vendor_id,
            "DeviceHello identity mismatch"
        );
        anyhow::ensure!(device.platform == self.device.platform, "Device platform mismatch");
        if device.product_name.is_some() && device.product_name != self.device.product_name {
            *self.hello_name.lock().unwrap_or_else(|e| e.into_inner()) = device.product_name.clone();
        }
        // which page build drives the device: an old tab left open keeps its old device code
        let client_build: String = hello_json["build"]
            .as_str()
            .unwrap_or("unknown")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(40)
            .collect();
        eprintln!(
            "{} event=device_hello session={} client_build={client_build} server_build={BUILD}{}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            if client_build == BUILD { "" } else { " stale_client=true" }
        );
        self.hello.cancel();
        let controller = BrowserController::new(
            self.device.platform,
            self.device.serial_number.clone(),
            outbound.clone(),
            self.cancel.clone(),
        );
        controller.set_log_session(&self.id);
        controller.set_control_fence(self.control.fence());
        self.controller.set(controller).map_err(|_| anyhow::anyhow!("Duplicate DeviceHello"))?;
        *self.state.lock().await = "connected".into();
        // Hello accepted. Device readiness then follows the browser's frame 17 events
        // (Android is ready at once: its executor predates events).
        outbound
            .send(Frame::json(relay::EVENT, 0, &json!({"ready":true,"deviceId":self.device.serial_number})))
            .await
            .map_err(|_| anyhow::anyhow!("Relay closed"))?;
        Ok(())
    }
    /// A frame 19 service call runs beside the executor traffic; its frame 18 reply carries the call's ID.
    fn service_call(self: &Arc<Self>, frame: Frame, outbound: mpsc::Sender<Frame>) -> anyhow::Result<()> {
        anyhow::ensure!(frame.request_id != 0, "Invalid service call");
        let id = frame.request_id;
        let input: Value = serde_json::from_slice(&frame.payload)?;
        let signing = input["service"] == "wdaSign";
        let limiter = if signing { &self.sign_calls } else { &self.service_calls };
        let Ok(permit) = limiter.clone().try_acquire_owned() else {
            let busy = json!({"ok":false,"error": if signing {
                "WDA signing is already in progress for this session"
            } else {
                "Too many service calls in flight"
            }});
            let _ = outbound.try_send(Frame::json(relay::SERVICE_REPLY, id, &busy));
            return Ok(());
        };
        let session = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Some(gateway) = session.gateway.upgrade() else {
                return;
            };
            let started = Instant::now();
            let caller = Caller {
                session_id: &session.id,
                platform: session.device.platform,
                device_id: &session.device.serial_number,
            };
            let call = gateway.services.call(caller, &input);
            let reply = tokio::select! {
                biased;
                _ = session.cancel.cancelled() => return,
                reply = call => reply,
            };
            // Only known names reach the log; the call itself may carry caller content.
            const KNOWN: [&str; 5] = ["fetch", "pairRecord.get", "pairRecord.put", "pairRecord.delete", "wdaSign"];
            let service = input["service"].as_str().filter(|name| KNOWN.contains(name)).unwrap_or("unknown");
            // Upstream errors may carry secrets; log only a stable service classification.
            let error = service_error_log(&reply);
            let status = reply["result"]["status"].as_u64().map(|s| format!(" status={s}")).unwrap_or_default();
            eprintln!(
                "{} event=service_call session={} service={service} ok={}{status} duration_ms={}{}",
                chrono::Utc::now().to_rfc3339(),
                session.id,
                reply["ok"] == true,
                started.elapsed().as_millis(),
                error
            );
            let _ = outbound.send(Frame::json(relay::SERVICE_REPLY, id, &reply)).await;
        });
        Ok(())
    }
    /// Common session protocol for WebSockets and trusted in-process transports.
    pub(crate) async fn receive_frame(
        self: &Arc<Self>,
        frame: Frame,
        outbound: mpsc::Sender<Frame>,
    ) -> anyhow::Result<()> {
        match frame.kind {
            relay::RESULT => {
                self.controller
                    .get()
                    .ok_or_else(|| anyhow::anyhow!("Result before DeviceHello"))?
                    .handle_result(frame)
                    .await
            }
            relay::EVENT => {
                self.controller.get().ok_or_else(|| anyhow::anyhow!("Event before DeviceHello"))?.handle_event(&frame)
            }
            relay::SERVICE_CALL => self.service_call(frame, outbound),
            relay::PING => outbound
                .send(Frame::json(relay::PONG, frame.request_id, &Value::Null))
                .await
                .map_err(|_| anyhow::anyhow!("Relay closed")),
            relay::PONG => Ok(()),
            _ => Err(anyhow::anyhow!("Invalid relay message")),
        }
    }
    async fn websocket(self: Arc<Self>, socket: WebSocket) {
        let (sink, mut source) = socket.split();
        let (outbound, frames) = mpsc::channel::<Frame>(64);
        let alive = Arc::new(AtomicBool::new(true));
        let writer_alive = alive.clone();
        let cancel = self.cancel.clone();
        let writer = tokio::spawn(crate::heartbeat::write_frames(
            sink,
            frames,
            writer_alive,
            cancel,
            self.id.clone(),
            self.close_reason.clone(),
        ));
        let deadline = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(deadline);
        let mut hello = false;
        let started = Instant::now();
        let mut frames_received = 0u64;
        let mut bytes_received = 0u64;
        eprintln!(
            "{} event=ws_opened session={} namespace={}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            self.namespace
        );
        let reason = loop {
            let next = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break "cancel",
                _ = &mut deadline, if !hello => break "hello_timeout",
                next = source.next() => next,
            };
            if let Some(Ok(Message::Binary(bytes))) = &next {
                frames_received += 1;
                bytes_received += bytes.len() as u64;
            }
            let result = match next {
                Some(Ok(Message::Binary(bytes))) => match Frame::decode(&bytes) {
                    Ok(frame) if !hello => {
                        hello = true;
                        self.hello(frame, outbound.clone()).await
                    }
                    Ok(frame) => self.receive_frame(frame, outbound.clone()).await,
                    Err(e) => Err(e.into()),
                },
                Some(Ok(Message::Pong(_))) => {
                    alive.store(true, Ordering::SeqCst);
                    Ok(())
                }
                Some(Ok(Message::Ping(_))) => Ok(()),
                Some(Ok(Message::Close(_))) => break "browser_close",
                Some(Err(_)) => break "socket_error",
                None => break "eof",
                _ => break "unsupported_frame",
            };
            if let Err(error) = result {
                // Only fixed categories leave this boundary: SDK/device error strings
                // may contain caller-supplied content or access-bearing URLs.
                let category = match error.to_string().as_str() {
                    "Invalid relay header" | "Invalid relay length" => "invalid_frame",
                    "Invalid device event" | "Device event identity mismatch" => "invalid_event",
                    "Invalid service call" => "invalid_service_call",
                    "Relay closed" => "relay_closed",
                    _ => "invalid_protocol_or_hello",
                };
                eprintln!(
                    "{} event=ws_protocol_error session={} category={category}",
                    chrono::Utc::now().to_rfc3339(),
                    self.id
                );
                break "protocol_error";
            }
        };
        self.close_reason.record(reason);
        let reason = self.close_reason.get();
        eprintln!(
            "{} event=ws_closed session={} namespace={} reason={reason} duration_ms={} frames_received={frames_received} bytes_received={bytes_received}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            self.namespace,
            started.elapsed().as_millis()
        );
        self.close_with_reason(reason).await;
        let _ = writer.await;
    }
}

/// Screens are JPEG; sniff the rare PNG/WebP frame instead of mislabelling it.
fn image_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}
async fn body(request: Request<Body>) -> Result<Value> {
    body_with_limit(request, MAX_PAYLOAD).await
}
async fn body_with_limit(request: Request<Body>, limit: usize) -> Result<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(request.into_body(), limit))
        .await
        .map_err(|_| ApiError::new(408, "Request body timeout"))?
        .map_err(|_| ApiError::new(413, "Request body too large"))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| ApiError::new(400, "Invalid JSON body"))?;
    if !value.is_object() {
        return Err(ApiError::new(400, "Invalid JSON body"));
    }
    Ok(value)
}
/// WebSocket subprotocol a relay client offers next to `ictl.token.<token>`;
/// the gateway selects it so browsers accept the upgrade.
const RELAY_PROTOCOL: &str = "ictl.relay";
/// The relay session token, preferring places that stay out of URLs and access
/// logs: an `Authorization: Bearer` header (non-browser clients), then an
/// `ictl.token.<token>` subprotocol (browsers cannot set WebSocket headers),
/// then the legacy `token` query parameter that `relayUrl` still carries.
/// The flag says whether the subprotocol form was used.
fn relay_token(headers: &axum::http::HeaderMap, url: &reqwest::Url) -> (String, bool) {
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty())
    {
        return (token.to_owned(), false);
    }
    let offered = headers.get_all("sec-websocket-protocol").iter().filter_map(|v| v.to_str().ok());
    if let Some(token) =
        offered.flat_map(|v| v.split(',')).find_map(|p| p.trim().strip_prefix("ictl.token.")).filter(|t| !t.is_empty())
    {
        return (token.to_owned(), true);
    }
    (url.query_pairs().find(|(k, _)| k == "token").map(|(_, v)| v.into_owned()).unwrap_or_default(), false)
}
/// Required authority is server policy; tokens and scoped capabilities stay in ictl-auth.
fn role_allows(role: Role, required: Role) -> bool {
    role == Role::Owner || role == required || required == Role::View
}

/// This whitelist is bounded by the pre-F1 CONTROL_ACCESS_TOKEN overrides.
/// A named role never substitutes for a session-only execution or approval capability.
fn session_role_allowed(role: Role, method: &Method, route: &[&str]) -> bool {
    let required = match (method, route) {
        (&Method::GET, ["frame.jpg"]) => Role::View,
        (&Method::POST, ["tasks", _, "stop"]) => Role::Operate,
        (&Method::POST, ["tasks", _, "confirm"] | ["takeover", _, "resume" | "reconcile"]) => Role::Owner,
        _ => return false,
    };
    role_allows(role, required)
}

// Explicit grants for trusted in-process attachments only. A relay/WebSocket connection
// alone never makes a session local. Deletion and signing remain capability-only.
fn local_session_role(method: &Method, route: &[&str]) -> Option<Role> {
    match (method, route) {
        (&Method::GET, [] | ["screen" | "screen.jpg" | "frame.jpg" | "preview" | "diagnostics"]) => Some(Role::View),
        (&Method::GET | &Method::POST | &Method::DELETE, ["mcp"]) => Some(Role::Operate),
        (
            &Method::POST,
            ["command" | "tasks" | "messages" | "attachments" | "diagnostics" | "client-log"]
            | ["tasks", _, "stop" | "instruction"],
        ) => Some(Role::Operate),
        (&Method::DELETE, ["attachments", _]) => Some(Role::Operate),
        (&Method::POST, ["tasks", _, "confirm"] | ["takeover", _, "resume" | "reconcile"]) => Some(Role::Owner),
        _ => None,
    }
}

fn require_role(who: Option<&ictl_auth::Who>, required: Role) -> Result<()> {
    match who {
        Some(who) if role_allows(who.role, required) => Ok(()),
        Some(_) => Err(ApiError::new(403, "Role denied")),
        None => Err(ApiError::new(401, "Authentication required")),
    }
}

/// autoConfirm pre-approves sensitive actions, so an operator cannot opt into it.
/// Scoped execution capabilities retain their existing task semantics.
fn require_auto_confirm_authority(who: Option<&ictl_auth::Who>, input: &Value) -> Result<()> {
    if input["autoConfirm"] == true && who.is_some_and(|w| w.role != Role::Owner) {
        return Err(ApiError::new(403, "Owner required to pre-approve task actions"));
    }
    Ok(())
}

fn login_host_allowed(g: &Gateway, headers: &http::HeaderMap) -> bool {
    let authorities: Vec<String> = g
        .config
        .origins
        .iter()
        .filter_map(|o| reqwest::Url::parse(o).ok())
        .chain(g.config.public_url.iter().cloned())
        .filter_map(|u| u.as_str().parse::<http::Uri>().ok()?.authority().map(|a| a.as_str().to_owned()))
        .collect();
    ictl_auth::host_allowed(headers, &authorities)
}

async fn handle(State(gateway): State<Arc<Gateway>>, request: Request<Body>) -> Response {
    let origin = request.headers().get("origin").and_then(|h| h.to_str().ok()).map(str::to_owned);
    if origin.as_ref().is_some_and(|o| !gateway.config.origins.contains(o)) {
        return ApiError::new(403, "Origin denied").into_response();
    }
    let mut response = match dispatch(gateway, request).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    };
    if let Some(origin) = origin {
        response.headers_mut().insert("access-control-allow-origin", origin.parse().unwrap());
        response.headers_mut().insert("access-control-expose-headers", "Mcp-Session-Id".parse().unwrap());
        response.headers_mut().insert("vary", "Origin".parse().unwrap());
    }
    response
}
async fn dispatch(g: Arc<Gateway>, request: Request<Body>) -> Result<Response> {
    let entered = Instant::now();
    let control_path = request.method() == Method::POST && request.uri().path().ends_with("/command")
        || request.method() == Method::GET
            && (request.uri().path().ends_with("/screen")
                || request.uri().path().ends_with("/screen.jpg")
                || request.uri().path().ends_with("/preview"));
    let control_deadline = control_path.then(ictl_protocol::ActionDeadline::admit);
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    if path == "/ios/device/ws" || path == "/device/ws" {
        let origin = request.headers().get("origin").and_then(|v| v.to_str().ok()).unwrap_or("");
        if !g.config.origins.contains(origin) {
            return Err(ApiError::new(403, "Origin denied"));
        }
        let query = reqwest::Url::parse(&format!("http://gateway{}", request.uri()))
            .map_err(|_| ApiError::new(400, "Invalid relay URL"))?;
        let (token, subprotocol) = relay_token(request.headers(), &query);
        let registry = g.registry.lock().await;
        let session = registry
            .sessions
            .values()
            .find(|s| !s.cancel.is_cancelled() && equal(&token, &s.token))
            .cloned()
            .ok_or_else(|| ApiError::new(401, "Authentication required"))?;
        drop(registry);
        let (mut parts, _) = request.into_parts();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .map_err(|_| ApiError::new(400, "Invalid WebSocket upgrade"))?;
        if session.attached.swap(true, Ordering::SeqCst) {
            return Err(ApiError::new(409, "Relay already connected"));
        }
        let ws = if subprotocol { ws.protocols([RELAY_PROTOCOL]) } else { ws };
        return Ok(ws
            .max_message_size(MAX_PAYLOAD + relay::HEADER)
            .max_frame_size(MAX_PAYLOAD + relay::HEADER)
            .on_upgrade(move |socket| session.websocket(socket))
            .into_response());
    }
    if method == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        response.headers_mut().insert(
            "access-control-allow-headers",
            "Authorization, Content-Type, Mcp-Session-Id, Mcp-Protocol-Version, Last-Event-ID, X-Phone-Session"
                .parse()
                .unwrap(),
        );
        response.headers_mut().insert("access-control-allow-methods", "GET,POST,DELETE,OPTIONS".parse().unwrap());
        return Ok(response);
    }
    if method == Method::GET && path == "/api/config" {
        let mut config = g.model.configuration().await;
        // the page compares it with its own build: an open tab older than the server says to reload
        config["build"] = json!(BUILD);
        return Ok(reply(200, config));
    }
    if path == "/login" && matches!(method, Method::GET | Method::POST) {
        if !login_host_allowed(&g, request.headers())
            || !ictl_auth::origin_allowed(request.headers(), |o| g.config.origins.contains(o), method == Method::POST)
        {
            return Err(ApiError::new(403, "Login origin denied"));
        }
        let verdict = if method == Method::POST {
            if !request
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some("application/x-www-form-urlencoded"))
            {
                return Err(ApiError::new(415, "Login form required"));
            }
            let bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(request.into_body(), 4096))
                .await
                .map_err(|_| ApiError::new(408, "Login form timeout"))?
                .map_err(|_| ApiError::new(413, "Login form too large"))?;
            ictl_auth::form_token(&bytes)
                .filter(|t| !t.trim().is_empty())
                .map_or(Verdict::Missing, |t| g.auth.try_token(&t))
        } else {
            Verdict::Missing
        };
        let mut response = ictl_auth::login_response_with_command(
            &g.auth,
            verdict,
            g.config.cookie_secure,
            "iphone-control-gateway token show <name>",
        );
        if method == Method::GET {
            *response.status_mut() = StatusCode::OK;
        }
        return Ok(response.map(Body::from));
    }
    if let Some(response) = crate::static_files::serve_mounted(&g.config.web_dist, &method, &path, &g.base_path).await {
        return Ok(response);
    }
    let token = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let identity = g.auth.identify_headers(request.headers());
    // The existing console tests its Bearer login at GET /api/sessions. Count wrong global
    // credentials too, while leaving scoped execution/approval requests out of the login bucket.
    let global_route =
        matches!(path.as_str(), "/mcp" | "/api/fleet" | "/api/fleet/tasks" | "/api/sessions" | "/api/apple")
            || path.starts_with("/api/apple/");
    if global_route && matches!(identity, Verdict::Wrong) && matches!(g.auth.failed(), Verdict::Limited) {
        return Err(ApiError::new(429, "Too many wrong tokens; try again in a minute"));
    }
    let who = match &identity {
        Verdict::Ok(who) => Some(who),
        _ => None,
    };
    if who.is_some_and(|w| !w.bearer)
        && (!login_host_allowed(&g, request.headers())
            || !ictl_auth::origin_allowed(
                request.headers(),
                |o| g.config.origins.contains(o),
                !matches!(method, Method::GET | Method::HEAD),
            ))
    {
        return Err(ApiError::new(403, "Cookie origin denied"));
    }
    if path == "/mcp" && matches!(method, Method::GET | Method::POST | Method::DELETE) {
        require_role(who, Role::Operate)?;
        return crate::mcp::serve_http(&g.mcp, request).await;
    }
    if path == "/api/fleet" || path == "/api/fleet/tasks" {
        require_role(who, if method == Method::GET && path == "/api/fleet" { Role::View } else { Role::Operate })?;
        return match (method, path.as_str()) {
            (Method::GET, "/api/fleet") => Ok(reply(200, g.fleet().await)),
            (Method::POST, "/api/fleet/tasks") => {
                let input = body_with_limit(request, 32 * 1024).await?;
                require_auto_confirm_authority(who, &input)?;
                Ok(reply(200, g.fleet_tasks(input).await?))
            }
            _ => Err(ApiError::new(404, "Route not found")),
        };
    }
    if method == Method::GET && path == "/api/sessions" {
        require_role(who, Role::Owner)?;
        return Ok(reply(200, json!({"sessions": g.list_sessions().await})));
    }
    if method == Method::POST && path == "/api/sessions" {
        require_role(who, Role::Owner)?;
        let host = request.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("127.0.0.1").to_owned();
        let scheme = request.extensions().get::<http::uri::Scheme>().map_or("http", |s| s.as_str()).to_owned();
        let input = body(request).await?;
        let device = validate_device(&input["device"]).map_err(|_| ApiError::new(400, "Invalid device identity"))?;
        let base = g
            .config
            .public_url
            .clone()
            .map(Ok)
            .unwrap_or_else(|| reqwest::Url::parse(&format!("{scheme}://{host}")))
            .map_err(|_| ApiError::new(400, "Invalid host"))?;
        let mut relay = base
            .join(&format!(
                "{}{}",
                g.base_path,
                if device.platform == Platform::Ios { "/ios/device/ws" } else { "/device/ws" }
            ))
            .map_err(|_| ApiError::new(400, "Invalid relay URL"))?;
        relay
            .set_scheme(if base.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| ApiError::new(400, "Invalid host"))?;
        let s = g.create_session(device).await?;
        relay.query_pairs_mut().append_pair("token", &s.token);
        return Ok(reply(
            201,
            json!({"id":s.id,"deviceId":s.device.serial_number,"token":s.token,"approvalToken":s.approval_token,"relayUrl":relay.as_str(),"state":"waiting_for_relay"}),
        ));
    }
    if path == "/api/apple" || path.starts_with("/api/apple/") {
        require_role(who, Role::Owner)?;
        return match (method, path.as_str()) {
            (Method::GET, "/api/apple") => Ok(reply(200, g.apple.status().await)),
            (Method::POST, "/api/apple/login") => {
                let input = body_with_limit(request, 4096).await?;
                Ok(reply(200, g.apple.login(&input).await?))
            }
            (Method::POST, "/api/apple/code") => {
                let input = body_with_limit(request, 1024).await?;
                Ok(reply(200, g.apple.code(&input).await?))
            }
            (Method::POST, "/api/apple/logout") => Ok(reply(200, g.apple.logout().await?)),
            _ => Err(ApiError::new(404, "Route not found")),
        };
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if parts.len() < 3 || parts[0] != "api" || parts[1] != "sessions" || Uuid::parse_str(parts[2]).is_err() {
        return Err(ApiError::new(404, "Route not found"));
    }
    let s = g
        .registry
        .lock()
        .await
        .sessions
        .get(parts[2])
        .cloned()
        .ok_or_else(|| ApiError::new(404, "Session not found"))?;
    let route = &parts[3..];
    if let (&Method::GET, ["media", key]) = (&method, route) {
        if s.cancel.is_cancelled() {
            return Err(ApiError::new(410, "Session closed"));
        }
        return s.attachments.serve(key).await;
    }
    // Global credentials retain only the legacy frame/task/approval overrides.
    // All other session routes require their existing scoped capability.
    let local_role = s.local_attached.then(|| local_session_role(&method, route)).flatten();
    let local_access = match (who, local_role) {
        (Some(who), Some(required)) => {
            require_role(Some(who), required)?;
            true
        }
        _ => false,
    };
    let global_access = local_access || who.is_some_and(|w| session_role_allowed(w.role, &method, route));
    let approval_route =
        matches!((&method, route), (&Method::POST, ["takeover", _, "resume" | "reconcile"] | ["tasks", _, "confirm"]));
    let command_route = matches!((&method, route), (&Method::POST, ["command"]));
    let human_authorized = equal(&token, &s.approval_token);
    let browser_approval = (approval_route || command_route) && equal(&token, &s.approval_token);
    if approval_route && !global_access && !browser_approval {
        return Err(ApiError::new(
            403,
            ictl_l10n::tr!(
                "需要人工批准凭据，MCP 执行令牌不能批准请求",
                "Human approval credentials required; an MCP execution token cannot approve requests"
            ),
        ));
    }
    if s.cancel.is_cancelled() {
        return Err(ApiError::new(401, "Authentication required"));
    }
    if !global_access && !browser_approval && !equal(&token, &s.token) {
        return Err(ApiError::new(401, "Authentication required"));
    }
    match (method, route) {
        (Method::GET | Method::POST | Method::DELETE, ["mcp"]) => crate::mcp::serve_http(&s.mcp, request).await,
        (Method::POST, ["takeover", takeover_id, "reconcile"]) => {
            let input = body(request).await?;
            if input["executorStopped"] != true
                || input["contactReleased"] != true
                || input["generation"].as_u64().is_none()
            {
                return Err(ApiError::new(400, "Confirm executorStopped, contactReleased and current generation"));
            }
            Ok(reply(200, s.mcp_activity.reconcile(takeover_id, input["generation"].as_u64().unwrap()).await?))
        }
        (Method::POST, ["takeover", takeover_id, "resume"]) => {
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["approved", "note"].contains(&k.as_str()))
                || !input["approved"].is_boolean()
                || input.get("note").is_some_and(|v| !v.is_string() && !v.is_null())
            {
                return Err(ApiError::new(400, "Invalid takeover resume request"));
            }
            let approved = input["approved"].as_bool().unwrap();
            let note = input.get("note").and_then(Value::as_str).unwrap_or("");
            Ok(reply(200, s.mcp_activity.resolve_takeover(takeover_id, approved, note).await?))
        }
        (Method::POST, ["diagnostics"]) => {
            // Allow all 64 streams with the expanded, strictly numeric window metrics.
            let input = body_with_limit(request, 64 * 1024).await?;
            crate::transport_diagnostics::record(&s.id, input)?;
            Ok(reply(200, json!({"recorded":true})))
        }
        (Method::POST, ["client-log"]) => {
            let input = body_with_limit(request, 128 * 1024).await?;
            let recorded = crate::client_log::record(&s.id, input)?;
            Ok(reply(200, json!({"recorded":recorded})))
        }
        (Method::POST, ["attachments"]) => {
            let input = body_with_limit(request, crate::attachments::MAX_UPLOAD_BODY).await?;
            Ok(reply(201, s.attachments.add(input).await?))
        }
        (Method::DELETE, ["attachments", attachment]) => {
            s.attachments.delete(attachment).await?;
            Ok(reply(200, json!({"deleted":true})))
        }
        (Method::GET, []) => {
            let mut snapshot = s.snapshot().await;
            if local_access && let Some(who) = who {
                snapshot["canOperate"] = json!(role_allows(who.role, Role::Operate));
                snapshot["canAdmin"] = json!(role_allows(who.role, Role::Owner));
                snapshot["canApprove"] = json!(who.role == Role::Owner);
            }
            Ok(reply(200, snapshot))
        }
        (Method::GET, ["diagnostics"]) if s.local_attached => {
            let snapshot = s.snapshot().await;
            Ok(reply(200, json!({"health":snapshot["health"], "device":snapshot["device"], "ready":snapshot["ready"]})))
        }
        #[cfg(not(feature = "ios-signing"))]
        (Method::GET, ["wda.ipa"]) if s.device.platform == Platform::Ios => {
            Err(ApiError::unavailable(ictl_l10n::ios_signing_unavailable()))
        }
        #[cfg(feature = "ios-signing")]
        (Method::GET, ["wda.ipa"]) if s.device.platform == Platform::Ios => {
            let (path, size) = g
                .apple
                .signed_ipa(&s.device.serial_number)
                .await
                .ok_or_else(|| ApiError::new(404, "WDA has not been signed for this device yet"))?;
            let file = tokio::fs::File::open(&path).await.map_err(|_| ApiError::new(404, "WDA package not found"))?;
            // Streamed; the package is tens of MB.
            let chunks = futures_util::stream::unfold(file, |mut file| async move {
                use tokio::io::AsyncReadExt;
                let mut buffer = vec![0; 256 * 1024];
                match file.read(&mut buffer).await {
                    Ok(0) => None,
                    Ok(n) => {
                        buffer.truncate(n);
                        Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buffer)), file))
                    }
                    Err(e) => Some((Err(e), file)),
                }
            });
            let mut response = Response::new(Body::from_stream(chunks));
            let headers = response.headers_mut();
            headers.insert("content-type", "application/octet-stream".parse().unwrap());
            headers.insert("content-length", size.into());
            headers.insert("content-disposition", "attachment; filename=\"WDA.ipa\"".parse().unwrap());
            headers.insert("cache-control", "no-store".parse().unwrap());
            Ok(response)
        }
        (Method::DELETE, []) => {
            eprintln!(
                "{} event=session_close_requested session={} reason=api_delete",
                chrono::Utc::now().to_rfc3339(),
                s.id
            );
            s.close_with_reason("api_deleted").await;
            Ok(reply(200, json!({"state":"closed"})))
        }
        (Method::POST, ["command"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            let input = body(request).await?;
            Ok(reply(
                200,
                s.run_command_admitted(input, s.cancel.clone(), entered, deadline, None, human_authorized).await?,
            ))
        }
        (Method::GET, ["screen"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            Ok(reply(200, s.screen_admitted(s.cancel.clone(), None, entered, deadline, true).await?.value))
        }
        (Method::GET, ["frame.jpg"]) => {
            let bytes = s.cached_frame().await.ok_or_else(|| ApiError::new(404, "No captured screen"))?;
            let mut response = Response::new(Body::from(bytes.to_vec()));
            response.headers_mut().insert("content-type", image_type(&bytes).parse().unwrap());
            response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
            Ok(response)
        }
        (Method::GET, ["screen.jpg"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            let bytes = s.screen_bytes(entered, deadline).await?;
            let mut response = Response::new(Body::from(bytes.to_vec()));
            response.headers_mut().insert("content-type", image_type(&bytes).parse().unwrap());
            response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
            Ok(response)
        }
        (Method::GET, ["preview"]) => {
            let deadline = control_deadline
                .expect("control route captured admission")
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
            let mut preview = s.preview_at(entered, deadline).await?;
            // `?image=0`: the client loads the picture from `screen.jpg`, so skip the base64 copy.
            if request.uri().query().is_some_and(|q| q.split('&').any(|kv| kv == "image=0"))
                && let Some(fields) = preview.as_object_mut()
            {
                fields.remove("imageBase64");
            }
            Ok(reply(200, preview))
        }
        (Method::POST, ["tasks"]) | (Method::POST, ["messages"]) => {
            let base = g.config.public_url.as_ref().map(|u| u.origin().ascii_serialization()).unwrap_or_else(|| {
                let scheme = request.extensions().get::<http::uri::Scheme>().map_or("http", |s| s.as_str());
                format!(
                    "{scheme}://{}",
                    request.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("127.0.0.1")
                )
            });
            let input = body(request).await?;
            if input
                .as_object()
                .unwrap()
                .keys()
                .any(|k| !["instruction", "model", "attachments", "autoConfirm"].contains(&k.as_str()))
                || input.get("autoConfirm").is_some_and(|v| !v.is_boolean())
            {
                return Err(ApiError::new(400, "Invalid task request"));
            }
            if local_access {
                require_auto_confirm_authority(who, &input)?;
            }
            let base = format!("{base}{}", g.base_path);
            let images = s.attachments.references(input.get("attachments"), &base, &s.id).await?;
            if route == ["messages"] && s.tasks.active().await {
                let task = s.tasks.snapshot().await;
                return Ok(reply(
                    200,
                    s.tasks
                        .message(task["id"].as_str().unwrap(), input["instruction"].as_str().unwrap_or(""), images)
                        .await?,
                ));
            }
            let model = g.model.select(input.get("model")).await?;
            s.ready().await?;
            Ok(reply(
                201,
                s.tasks
                    .start(
                        s.clone(),
                        input["instruction"].as_str().unwrap_or(""),
                        model,
                        images,
                        input["autoConfirm"] == true,
                    )
                    .await?,
            ))
        }
        (Method::POST, ["tasks", task, "stop"]) => {
            if !body(request).await?.as_object().unwrap().is_empty() {
                return Err(ApiError::new(400, "Invalid stop request"));
            }
            Ok(reply(200, s.tasks.stop(task).await?))
        }
        (Method::POST, ["tasks", task, "instruction"]) => {
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["instruction"].contains(&k.as_str()))
                || !input["instruction"].is_string()
            {
                return Err(ApiError::new(400, "Invalid instruction update"));
            }
            Ok(reply(200, s.tasks.steer(task, input["instruction"].as_str().unwrap()).await?))
        }
        (Method::POST, ["tasks", task, "confirm"]) => {
            let input = body(request).await?;
            if input.as_object().unwrap().keys().any(|k| !["actionId", "approved"].contains(&k.as_str()))
                || !input["actionId"].is_string()
                || !input["approved"].is_boolean()
            {
                return Err(ApiError::new(400, "Invalid confirmation request"));
            }
            Ok(reply(
                200,
                s.tasks
                    .confirm(task, input["actionId"].as_str().unwrap(), input["approved"].as_bool().unwrap())
                    .await?,
            ))
        }
        _ => Err(ApiError::new(404, "Route not found")),
    }
}

/// Upstream geometry maps raster pixels to logical device points, including crops.
pub(crate) fn coordinate_mapping(image: &Value) -> Value {
    if image["coordinateMapping"].is_object() {
        return image["coordinateMapping"].clone();
    }
    let g = &image["geometry"];
    match g["coordinate_scale"].as_f64().filter(|s| s.is_finite() && *s > 0.0) {
        Some(scale) => {
            json!({"offsetX":g["region"]["x"],"offsetY":g["region"]["y"],"scaleX":1.0/scale,"scaleY":1.0/scale})
        }
        None => Value::Null,
    }
}

#[cfg(test)]
pub(crate) mod boundary_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    pub(crate) async fn fixture() -> (Arc<Gateway>, Arc<Session>, Arc<AtomicUsize>, tempfile::TempDir) {
        fixture_with_input(false, false).await
    }
    async fn fixture_with_input(
        delay_input: bool,
        unknown_input: bool,
    ) -> (Arc<Gateway>, Arc<Session>, Arc<AtomicUsize>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::new(
            Config {
                token: "fixture".into(),
                tokens_file: Some(dir.path().join("gateway-tokens.json")),
                cookie_secure: false,
                port: 8787,
                origins: HashSet::from(["http://localhost".into()]),
                public_url: None,
                runtime: dir.path().into(),
                web_dist: dir.path().into(),
                ddi_url: None,
                apple: Default::default(),
            },
            Model::new(&HashMap::new()).unwrap(),
        )
        .await
        .unwrap();
        let device = Device {
            platform: Platform::Android,
            serial_number: "android:fixture".into(),
            vendor_id: 1,
            product_id: 1,
            product_name: None,
        };
        let session = gateway.create_session(device).await.unwrap();
        let (outbound, mut frames) = mpsc::channel(10);
        let controller = BrowserController::new(
            Platform::Android,
            session.device.serial_number.clone(),
            outbound,
            session.cancel.clone(),
        );
        assert!(session.controller.set(controller.clone()).is_ok());
        let sent = Arc::new(AtomicUsize::new(0));
        let counter = sent.clone();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if frame.kind == relay::REQUEST {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let request: Value = serde_json::from_slice(&frame.payload).unwrap();
                    // Screenshots answer slowly so identical reads can pile up behind them.
                    if request["request"]["op"] == "screenshot" {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    if delay_input && request["request"]["op"] == "tap" {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    let result = if unknown_input && request["request"]["op"] == "tap" {
                        json!({"kind":"error","message":"lost input receipt","failure":{"delivery":"unknown","stage":"reply"}})
                    } else if request["request"]["op"] == "screenshot" {
                        json!({"kind":"image","jpeg_base64":"/9j/","caption":"fixture"})
                    } else {
                        json!({"kind":"text","text":"dispatched"})
                    };
                    controller
                        .handle_result(crate::relay::Frame::json(
                            crate::relay::RESULT,
                            frame.request_id,
                            &json!({"deviceId":"android:fixture","result":result}),
                        ))
                        .await
                        .unwrap();
                }
            }
        });
        (gateway, session, sent, dir)
    }
    pub(crate) async fn call(
        g: &Arc<Gateway>,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if !token.is_empty() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = match body {
            Some(b) => request.header("content-type", "application/json").body(Body::from(b.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = match dispatch(g.clone(), request).await {
            Ok(r) => r,
            Err(e) => e.into_response(),
        };
        let status = response.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(response.into_body()).await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(crate) fn role_tokens(g: &Gateway) -> Vec<Entry> {
        let store = TokenStore::new(g.config.tokens_file.clone().unwrap());
        let mut entries: Vec<_> = [Role::Owner, Role::Operate, Role::View]
            .into_iter()
            .map(|role| store.add(role.name(), role).unwrap())
            .collect();
        entries.push(Entry { name: "bootstrap".into(), role: Role::Owner, token: "fixture".into(), created: 0 });
        entries
    }

    #[tokio::test]
    async fn named_roles_read_fleet_and_cached_frames_only() {
        let (g, session, sent, _dir) = fixture().await;
        session.cache_screen(Value::Null, Some(Arc::from(&b"\xff\xd8\xfffixture"[..]))).await;
        for entry in role_tokens(&g) {
            assert_eq!(call(&g, Method::GET, "/api/fleet", &entry.token, None).await.0, 200, "{} fleet", entry.name);
            let response = dispatch(
                g.clone(),
                Request::get(format!("/api/sessions/{}/frame.jpg", session.id))
                    .header("authorization", format!("Bearer {}", entry.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(response.status().as_u16(), 200, "{} cached frame", entry.name);
        }
        assert_eq!(sent.load(Ordering::SeqCst), 0, "global reads never ask the device for a fresh observation");
        assert_eq!(session.token.len(), 64);
        assert_eq!(session.approval_token.len(), 64);
        assert!(!equal(&session.token, &session.approval_token));
        g.close().await;
    }

    async fn wait_for_task_release(session: &Session) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while session.control.task_owned() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("stopped task releases its execution lease");
    }

    #[tokio::test]
    async fn named_roles_are_refused_on_all_session_only_routes() {
        let (g, session, sent, _dir) = fixture().await;
        let base = format!("/api/sessions/{}", session.id);
        let routes = [
            (Method::GET, ""),
            (Method::DELETE, ""),
            (Method::GET, "screen"),
            (Method::GET, "screen.jpg"),
            (Method::GET, "preview"),
            (Method::GET, "wda.ipa"),
            (Method::POST, "command"),
            (Method::GET, "mcp"),
            (Method::POST, "mcp"),
            (Method::DELETE, "mcp"),
            (Method::POST, "tasks"),
            (Method::POST, "messages"),
            (Method::POST, "tasks/missing/instruction"),
            (Method::POST, "attachments"),
            (Method::DELETE, "attachments/missing"),
            (Method::POST, "diagnostics"),
            (Method::POST, "client-log"),
        ];
        for entry in role_tokens(&g) {
            let who = g.auth.verify_token(&entry.token).unwrap();
            let cookie = g.auth.cookie_for(&who, false);
            let pair = cookie.split(';').next().unwrap();
            for (method, route) in &routes {
                let path = if route.is_empty() { base.clone() } else { format!("{base}/{route}") };
                for bearer in [true, false] {
                    let request = Request::builder()
                        .method(method.clone())
                        .uri(&path)
                        .header("host", "localhost")
                        .header("origin", "http://localhost")
                        .header("content-type", "application/json");
                    let request = if bearer {
                        request.header("authorization", format!("Bearer {}", entry.token))
                    } else {
                        request.header("cookie", pair)
                    }
                    .body(Body::from("{}"))
                    .unwrap();
                    assert_eq!(
                        handle(State(g.clone()), request).await.status().as_u16(),
                        401,
                        "{} {method} {route}, bearer={bearer}: global roles cannot replace scoped capabilities",
                        entry.name
                    );
                }
            }
        }
        assert_eq!(sent.load(Ordering::SeqCst), 0, "reject before dispatch or body validation");
        // Possession of the execution/approval capabilities keeps its pre-F1 meaning.
        assert_eq!(call(&g, Method::GET, &base, &session.token, None).await.0, 200);
        assert_eq!(
            call(&g, Method::POST, &format!("{base}/command"), &session.token, Some(tap("scoped"))).await.0,
            200
        );
        assert_eq!(
            call(&g, Method::POST, &format!("{base}/command"), &session.approval_token, Some(tap("human"))).await.0,
            200
        );
        assert_eq!(call(&g, Method::DELETE, &base, &session.token, None).await.0, 200);
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_start_fleet_tasks() {
        let (g, session, _, _dir) = fixture().await;
        for entry in role_tokens(&g) {
            let (status, result) = call(
                &g,
                Method::POST,
                "/api/fleet/tasks",
                &entry.token,
                Some(json!({"sessions":[session.id], "instruction":"Inspect the phone"})),
            )
            .await;
            assert_eq!(status, if entry.role == Role::View { 403 } else { 200 }, "{} fleet tasks", entry.name);
            if entry.role != Role::View {
                assert_eq!(result["results"][0]["ok"], true, "{result}");
                let task = result["results"][0]["task"]["id"].as_str().unwrap();
                assert_eq!(
                    call(
                        &g,
                        Method::POST,
                        &format!("/api/sessions/{}/tasks/{task}/stop", session.id),
                        &entry.token,
                        Some(json!({}))
                    )
                    .await
                    .0,
                    200
                );
                wait_for_task_release(&session).await;
            }
        }
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_reserve_session_registration_for_owner_and_deletion_for_capabilities() {
        let (g, session, _, _dir) = fixture().await;
        for entry in role_tokens(&g) {
            let owner = entry.role == Role::Owner;
            assert_eq!(
                call(&g, Method::GET, "/api/sessions", &entry.token, None).await.0,
                if owner { 200 } else { 403 },
                "{} list sessions",
                entry.name
            );
            let mut device = session.device.clone();
            device.serial_number = format!("android:registration-{}", entry.name);
            let (status, created) =
                call(&g, Method::POST, "/api/sessions", &entry.token, Some(json!({"device":device}))).await;
            assert_eq!(status, if owner { 201 } else { 403 }, "{} create session", entry.name);
            let id = created["id"].as_str().unwrap_or(&session.id);
            let route = format!("/api/sessions/{id}");
            assert_eq!(
                call(&g, Method::DELETE, &route, &entry.token, None).await.0,
                401,
                "{} cannot delete with a global credential",
                entry.name
            );
            if owner {
                assert_eq!(call(&g, Method::DELETE, &route, created["token"].as_str().unwrap(), None).await.0, 200);
            }
        }
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_reserve_apple_admin_for_owner() {
        let (g, _, _, _dir) = fixture().await;
        for entry in role_tokens(&g) {
            for (method, path, input) in [
                (Method::GET, "/api/apple", None),
                (Method::POST, "/api/apple/login", Some(json!({}))),
                (Method::POST, "/api/apple/code", Some(json!({}))),
                (Method::POST, "/api/apple/logout", Some(json!({}))),
            ] {
                let status = call(&g, method, path, &entry.token, input).await.0;
                if entry.role == Role::Owner {
                    assert!(![401, 403].contains(&status), "{} {path}", entry.name);
                } else {
                    assert_eq!(status, 403, "{} {path}", entry.name);
                }
            }
        }
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_reserve_human_approval_and_reconciliation_for_owner() {
        let (g, session, _, _dir) = fixture().await;
        let base = format!("/api/sessions/{}", session.id);
        for entry in role_tokens(&g) {
            let (status, _) = call(
                &g,
                Method::POST,
                &format!("{base}/tasks/missing/confirm"),
                &entry.token,
                Some(json!({"actionId":"pending", "approved":true})),
            )
            .await;
            assert_eq!(status, if entry.role == Role::Owner { 409 } else { 403 }, "{} task confirm", entry.name);
            for route in ["resume", "reconcile"] {
                let status =
                    call(&g, Method::POST, &format!("{base}/takeover/missing/{route}"), &entry.token, Some(json!({})))
                        .await
                        .0;
                assert_eq!(
                    status,
                    if entry.role == Role::Owner { 400 } else { 403 },
                    "{} takeover {route}",
                    entry.name
                );
            }
        }
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_cannot_preapprove_task_actions_without_owner() {
        let (g, _, _, _dir) = fixture().await;
        for entry in role_tokens(&g) {
            let status =
                call(&g, Method::POST, "/api/fleet/tasks", &entry.token, Some(json!({"autoConfirm":true}))).await.0;
            assert_eq!(status, if entry.role == Role::Owner { 400 } else { 403 }, "{} fleet pre-approval", entry.name);
        }
        g.close().await;
    }

    #[tokio::test]
    async fn named_roles_do_not_replace_scoped_relay_credentials() {
        let (g, _, _, _dir) = fixture().await;
        for entry in role_tokens(&g) {
            let request = Request::get("/device/ws")
                .header("origin", "http://localhost")
                .header("authorization", format!("Bearer {}", entry.token))
                .body(Body::empty())
                .unwrap();
            assert_eq!(dispatch(g.clone(), request).await.err().unwrap().status, 401, "{} relay", entry.name);
        }
        g.close().await;
    }

    fn login_request(token: &str) -> Request<Body> {
        Request::post("/login")
            .header("host", "localhost")
            .header("origin", "http://localhost")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("token={token}")))
            .unwrap()
    }

    #[tokio::test]
    async fn cookie_login_revocation_and_csrf_checks() {
        let (g, session, _, _dir) = fixture().await;
        let store = TokenStore::new(g.config.tokens_file.clone().unwrap());
        let view = store.add("screen", Role::View).unwrap();
        let page =
            handle(State(g.clone()), Request::get("/login").header("host", "localhost").body(Body::empty()).unwrap())
                .await;
        assert_eq!(page.status(), 200);
        let page = to_bytes(page.into_body(), 100_000).await.unwrap();
        assert!(String::from_utf8_lossy(&page).contains("iphone-control-gateway token show"));
        let response = handle(State(g.clone()), login_request(&view.token)).await;
        assert_eq!(response.status(), 303);
        assert_eq!(response.headers()["location"], "/");
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains("Secure") && !cookie.contains(&view.token));
        let cookie = cookie.split(';').next().unwrap().to_owned();
        let read = || {
            Request::get("/api/fleet")
                .header("host", "localhost")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(handle(State(g.clone()), read()).await.status(), 200);
        let write = Request::post("/api/fleet/tasks")
            .header("host", "localhost")
            .header("cookie", &cookie)
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(handle(State(g.clone()), write).await.status(), 403, "cookies need Origin on writes");
        let foreign = Request::get("/api/fleet")
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        assert_eq!(handle(State(g.clone()), foreign).await.status(), 403);
        // An explicit scoped bearer retains its meaning even with an ambient, less privileged cookie.
        let scoped = Request::get(format!("/api/sessions/{}", session.id))
            .header("authorization", format!("Bearer {}", session.token))
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(handle(State(g.clone()), scoped).await.status(), 200);
        store.renew("screen").unwrap();
        assert_eq!(handle(State(g.clone()), read()).await.status(), 401);
        for (host, origin, site) in [
            ("evil.example", "http://localhost", "same-origin"),
            ("localhost", "https://evil.example", "same-origin"),
            ("localhost", "http://localhost", "cross-site"),
        ] {
            let mut request = login_request("fixture");
            request.headers_mut().insert("host", host.parse().unwrap());
            request.headers_mut().insert("origin", origin.parse().unwrap());
            request.headers_mut().insert("sec-fetch-site", site.parse().unwrap());
            assert_eq!(handle(State(g.clone()), request).await.status(), 403);
        }
        g.close().await;
    }

    #[tokio::test]
    async fn login_rate_limit_preserves_valid_bootstrap_and_named_logins() {
        let (g, _, _, _dir) = fixture().await;
        let named = TokenStore::new(g.config.tokens_file.clone().unwrap()).add("operator", Role::Operate).unwrap();
        for _ in 0..20 {
            assert_eq!(handle(State(g.clone()), login_request("wrong")).await.status(), 401);
        }
        let limited = handle(State(g.clone()), login_request("wrong")).await;
        assert_eq!(limited.status(), 429);
        assert_eq!(limited.headers()["retry-after"], "60");
        for token in ["fixture", &named.token] {
            assert_eq!(handle(State(g.clone()), login_request(token)).await.status(), 303);
        }
        assert_eq!(
            call(&g, Method::GET, "/api/sessions", "wrong", None).await.0,
            429,
            "the existing console Bearer login uses the same limiter"
        );
        // Scoped clients do not consume the login attempt allowance.
        assert_eq!(call(&g, Method::GET, "/api/fleet", "fixture", None).await.0, 200);
        g.close().await;
    }

    #[tokio::test]
    async fn takeover_blocks_mcp_inputs_until_human_returns_and_ai_observes() {
        let (gateway, session, sent, _dir) = fixture().await;
        let tap = ictl_protocol::Request::Tap { x: 5.0, y: 7.0, count: 1 };
        let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
        let blocked = session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap();
        assert_eq!(blocked.delivery(&tap), ictl_protocol::Delivery::NotSent);
        assert!(matches!(blocked, ictl_protocol::Response::Error { .. }));
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        let screenshot = ictl_protocol::Request::Screenshot { region: None };
        assert!(matches!(
            session.execute_mcp_request(&screenshot, CancellationToken::new()).await.unwrap(),
            ictl_protocol::Response::Image { .. }
        ));
        session.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
        assert!(matches!(
            session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap(),
            ictl_protocol::Response::Error { .. }
        ));
        session.execute_mcp_request(&screenshot, CancellationToken::new()).await.unwrap();
        assert!(matches!(
            session.execute_mcp_request(&tap, CancellationToken::new()).await.unwrap(),
            ictl_protocol::Response::Text { .. }
        ));
        assert_eq!(sent.load(Ordering::SeqCst), 3);
        gateway.close().await;
    }

    #[tokio::test]
    async fn queued_mcp_action_is_rechecked_at_dispatch_and_manual_input_is_allowed() {
        let (gateway, session, sent, _dir) = fixture().await;
        let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
        // This job represents an MCP action admitted before takeover but still waiting in the queue.
        let value = json!({"op":"tap","x":5,"y":7,"count":1});
        let result = session
            .execute(JobRequest::Command(value.clone(), true), CancellationToken::new(), None, Instant::now())
            .await
            .unwrap();
        assert_eq!(result.value["failure"]["delivery"], "not_sent");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        session
            .execute(JobRequest::Command(value, false), CancellationToken::new(), None, Instant::now())
            .await
            .unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        session.mcp_activity.resolve_takeover(&id, true, "").await.unwrap();
        gateway.close().await;
    }

    #[tokio::test]
    async fn mcp_session_token_cannot_approve_takeover_or_task() {
        let (gateway, session, _, _dir) = fixture().await;
        let (id, _wait) = session.mcp_activity.request_takeover("Inspect".into()).await.unwrap();
        let route = format!("/api/sessions/{}/takeover/{id}/resume", session.id);
        assert_eq!(call(&gateway, Method::POST, &route, &session.token, Some(json!({"approved":true}))).await.0, 403);
        assert_eq!(
            call(
                &gateway,
                Method::POST,
                &format!("/api/sessions/{}/tasks/missing/confirm", session.id),
                &session.token,
                Some(json!({"approved":true}))
            )
            .await
            .0,
            403
        );
        assert_eq!(
            call(&gateway, Method::POST, &route, &session.approval_token, Some(json!({"approved":true}))).await.0,
            200
        );
        let (id, _wait) = session.mcp_activity.request_takeover("Again".into()).await.unwrap();
        let route = format!("/api/sessions/{}/takeover/{id}/resume", session.id);
        assert_eq!(call(&gateway, Method::POST, &route, "fixture", Some(json!({"approved":true}))).await.0, 200);
        gateway.close().await;
    }

    #[tokio::test]
    async fn degraded_device_is_dispatchable_but_not_ready_in_summary_or_fleet() {
        let (gateway, session, _, _dir) = fixture().await;
        session.controller.get().unwrap().handle_event(&relay::Frame::json(relay::EVENT, 0, &json!({"deviceId":session.device.serial_number,"event":{"type":"state","state":"degraded","message":"DDI unavailable","detail":{"ddi":false}}}))).unwrap();
        assert!(session.controller.get().unwrap().state().accepting());
        assert!(!session.summary().await.ready);
        assert_eq!(session.fleet_card().await["ready"], false);
        assert_eq!(session.controller.get().unwrap().snapshot()["ready"], false);
        assert_eq!(session.controller.get().unwrap().snapshot()["device"]["message"], "DDI unavailable");
        gateway.close().await;
    }

    #[tokio::test]
    async fn u1_cached_preview_keeps_capture_identity_age_and_staleness() {
        let (gateway, session, sent, _dir) = fixture().await;
        *session.latest_screen.lock().await = Some(CapturedScreen {
            revision: 7,
            at: Instant::now() - Duration::from_secs(6),
            fresh: false,
            image: json!({"capturedAt":"original-capture","deviceId":"android:fixture"}),
            jpeg: None,
        });
        for _ in 0..2 {
            let image = session.cached_preview().await;
            assert_eq!(image["capturedAt"], "original-capture");
            assert_eq!(image["frameRevision"], 7);
            assert_eq!(image["frameFresh"], false);
            assert!(image["frameAgeMs"].as_u64().unwrap() >= 6000);
        }
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        gateway.close().await;
    }

    #[tokio::test]
    async fn fleet_frame_revision_advances_only_when_a_frame_is_captured() {
        let (gateway, session, _, _dir) = fixture().await;
        assert!(session.fleet_card().await["frameRevision"].is_null());
        for revision in 1..=2 {
            session.cache_screen(Value::Null, Some(Arc::from(&b"frame"[..]))).await;
            for _ in 0..2 {
                assert_eq!(session.fleet_card().await["frameRevision"], revision);
            }
        }
        gateway.close().await;
    }

    #[tokio::test]
    async fn shutdown_waits_until_gateway_close_finishes() {
        let (gateway, session, _, _dir) = fixture().await;
        let closing = session.close_lock.lock().await;
        let serving = tokio::spawn(crate::server::serve_with_shutdown(std::future::pending, gateway.clone(), async {}));
        tokio::time::timeout(Duration::from_secs(5), gateway.cancel.cancelled()).await.unwrap();
        assert!(!serving.is_finished());
        assert!(gateway.registry.lock().await.sessions.contains_key(&session.id));
        drop(closing);
        serving.await.unwrap().unwrap();
        assert!(gateway.registry.lock().await.sessions.is_empty());
        assert!(!session.socket_dir.exists());
        assert!(*session.close_lock.lock().await);
    }

    #[tokio::test]
    async fn static_index_never_intercepts_mcp_authentication() {
        let (gateway, _, _, dir) = fixture().await;
        std::fs::write(dir.path().join("index.html"), "<html>app</html>").unwrap();
        assert_eq!(call(&gateway, Method::GET, "/mcp", "", None).await.0, 401);
        let response = dispatch(
            gateway.clone(),
            Request::get("/mcp")
                .header("authorization", "Bearer fixture")
                .header("accept", "text/event-stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(!response.headers().get("content-type").is_some_and(|v| v.as_bytes().starts_with(b"text/html")));
        for path in ["/mcp/", "/mcp/child", "/%6dcp"] {
            assert!(crate::static_files::serve(dir.path(), &Method::GET, path).await.is_none());
        }
        gateway.close().await;
    }

    #[tokio::test]
    async fn fleet_lists_devices_and_starts_tasks_only_for_the_controller_token() {
        let (gateway, session, sent, _dir) = fixture().await;
        assert_eq!(call(&gateway, Method::GET, "/api/fleet", "", None).await.0, 401);
        assert_eq!(call(&gateway, Method::GET, "/api/fleet", &session.token, None).await.0, 401);
        let (status, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
        assert_eq!(status, 200);
        let card = &fleet["devices"][0];
        assert_eq!(card["id"], session.id.as_str());
        assert_eq!(card["deviceId"], "android:fixture");
        assert_eq!(card["platform"], "android");
        assert!(card["task"].is_null() || card["task"].is_object(), "{card}");
        assert!(card["frameAgeMs"].is_null(), "no frame captured yet: {card}");

        let task = |body: Value| call(&gateway, Method::POST, "/api/fleet/tasks", "fixture", Some(body));
        for bad in [
            json!({"sessions":[session.id], "instruction":"  "}),
            json!({"sessions":[], "instruction":"打开设置"}),
            json!({"sessions":[session.id, 7], "instruction":"打开设置"}),
            json!({"sessions":[session.id], "instruction":"打开设置", "extra":1}),
            json!({"sessions":[session.id], "instruction":"打开设置", "autoConfirm":"yes"}),
        ] {
            assert_eq!(task(bad.clone()).await.0, 400, "{bad}");
        }
        assert_eq!(
            call(
                &gateway,
                Method::POST,
                "/api/fleet/tasks",
                &session.token,
                Some(json!({"sessions":[session.id],"instruction":"打开设置"}))
            )
            .await
            .0,
            401
        );
        // each device answers on its own: the connected one starts (or, without an AI model, refuses), an unknown
        // session is reported missing
        let (status, out) =
            task(json!({"sessions":[session.id, "00000000-0000-0000-0000-000000000000"], "instruction":"打开设置"}))
                .await;
        assert_eq!(status, 200, "{out}");
        let results = out["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["session"], session.id.as_str());
        assert_eq!((results[1]["ok"].clone(), results[1]["status"].clone()), (json!(false), json!(404)), "{out}");
        if results[0]["ok"] == true {
            assert_eq!(results[0]["task"]["instruction"], "打开设置");
            // the console stops it with the controller token
            let id = results[0]["task"]["id"].as_str().unwrap();
            let stop = format!("/api/sessions/{}/tasks/{id}/stop", session.id);
            let (status, stopped) = call(&gateway, Method::POST, &stop, "fixture", Some(json!({}))).await;
            assert_eq!(status, 200, "{stopped}");
            let (_, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
            assert_eq!(fleet["devices"][0]["task"]["id"], id);
        } else {
            assert!(results[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{out}");
            assert_eq!(sent.load(Ordering::SeqCst), 0);
        }
        gateway.cancel.cancel();
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn controller_token_watches_frames_and_stops_tasks_but_cannot_drive_the_phone() {
        let (gateway, session, sent, _dir) = fixture().await;
        let base = format!("/api/sessions/{}", session.id);
        // no frame yet, and reading it never asks the phone for one
        assert_eq!(call(&gateway, Method::GET, &format!("{base}/frame.jpg"), "fixture", None).await.0, 404);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        *session.latest_screen.lock().await = Some(CapturedScreen {
            revision: 1,
            at: Instant::now(),
            fresh: true,
            image: Value::Null,
            jpeg: Some(Arc::from(&b"\xff\xd8\xff\xe0fixture"[..])),
        });
        let request = Request::get(format!("{base}/frame.jpg"))
            .header("authorization", "Bearer fixture")
            .body(Body::empty())
            .unwrap();
        let response = dispatch(gateway.clone(), request).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.headers()["content-type"], "image/jpeg");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        let (_, fleet) = call(&gateway, Method::GET, "/api/fleet", "fixture", None).await;
        assert!(fleet["devices"][0]["frameAgeMs"].is_u64(), "{fleet}");
        // stopping an unknown task is answered by the task manager, not refused as unauthenticated
        let (status, _) =
            call(&gateway, Method::POST, &format!("{base}/tasks/none/stop"), "fixture", Some(json!({}))).await;
        assert_ne!(status, 401);
        // but the controller token is not this session's token for anything else
        for (method, route, body) in [
            (Method::POST, "command", Some(tap("admin"))),
            (Method::GET, "screen.jpg", None),
            (Method::GET, "", None),
            (Method::DELETE, "", None),
        ] {
            let path = if route.is_empty() { base.clone() } else { format!("{base}/{route}") };
            assert_eq!(call(&gateway, method.clone(), &path, "fixture", body).await.0, 401, "{method} {route}");
        }
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        gateway.cancel.cancel();
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn deadline_is_rechecked_after_readiness_wait_without_reset() {
        let (gateway, _manual_session, _, _dir) = fixture().await;
        let device = Device {
            platform: Platform::Ios,
            serial_number: "b".repeat(40),
            vendor_id: 1452,
            product_id: 4776,
            product_name: None,
        };
        let session = gateway.create_session(device.clone()).await.unwrap();
        // The browser never reports this iPhone ready.
        let (outbound, _frames) = mpsc::channel(10);
        let browser = BrowserController::new(Platform::Ios, device.serial_number, outbound, session.cancel.clone());
        assert!(session.controller.set(browser).is_ok());
        let deadline =
            ictl_protocol::ActionDeadline::parse(json!(ictl_protocol::monotonic_ns().unwrap() + 40_000_000)).unwrap();
        tokio::time::pause();
        let running = session.clone();
        let operation = tokio::spawn(async move {
            running
                .execute(
                    JobRequest::Command(json!({"op":"tap","x":1,"y":2}), false),
                    running.cancel.clone(),
                    Some(deadline),
                    Instant::now(),
                )
                .await
        });
        tokio::task::yield_now().await;
        // Only a short monotonic deadline elapses; the 30s readiness timer is virtual.
        std::thread::sleep(Duration::from_millis(60));
        tokio::time::advance(Duration::from_secs(30)).await;
        let result = operation.await.unwrap();
        assert!(matches!(&result, Err(e) if e.status == 409 && e.message.contains("expired")), "{result:?}");
        gateway.cancel.cancel();
    }

    fn tap(id: &str) -> Value {
        json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_tap","args":{"x":1,"y":2}})
    }

    #[tokio::test]
    async fn expired_gateway_admission_never_dispatches_or_renews_duplicate() {
        let (_gateway, session, sent, _dir) = fixture().await;
        let deadline =
            ictl_protocol::ActionDeadline::admit_at(ictl_protocol::monotonic_ns().unwrap() - 31_000_000_000).unwrap();
        let entered = Instant::now() - Duration::from_secs(31);
        let first = session.run_command_at(tap("expired"), session.cancel.clone(), entered, deadline).await;
        assert!(matches!(&first, Err(error) if error.status == 409 && error.message.contains("expired")), "{first:?}");
        let retry = session.run_command(tap("expired"), session.cancel.clone()).await;
        assert!(matches!(&retry, Err(error) if error.message.contains("expired")), "{retry:?}");
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        let fresh = session.run_command(tap("fresh"), session.cancel.clone()).await.unwrap();
        assert_eq!(session.run_command(tap("fresh"), session.cancel.clone()).await.unwrap(), fresh);
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn a_task_waits_for_a_running_command_instead_of_failing() {
        let (_gateway, session, _sent, _dir) = fixture().await;
        // a preview screenshot in flight
        let permit = session.manual_admission().unwrap();
        let claiming = {
            let session = session.clone();
            tokio::spawn(async move { session.claim_task().await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!claiming.is_finished(), "the task waits while the command runs");
        drop(permit);
        claiming.await.unwrap().expect("the task takes control once the command is done");
        // a task owning the session refuses another at once
        let lease = session.claim_task().await.unwrap();
        let started = Instant::now();
        assert!(session.claim_task().await.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(lease);
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn command_ids_are_capped_per_session_without_dispatch() {
        let (_gateway, session, sent, _dir) = fixture().await;
        session.commands.lock().await.used.extend((0..10000).map(|n| format!("used-{n}")));
        let error = session.run_command(tap("one-too-many"), session.cancel.clone()).await.unwrap_err();
        assert_eq!((error.status, error.message.as_str()), (429, "Session command-ID limit reached"));
        let replay = session.run_command(tap("used-7"), session.cancel.clone()).await.unwrap_err();
        assert!(replay.message.contains("cannot be replayed"), "{}", replay.message);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn mcp_reads_are_not_shared_and_each_trace_counts_its_own_io() {
        use crate::mcp::{CALL_TRACE, CallTrace};
        let (_gateway, session, sent, _dir) = fixture().await;
        let first = CallTrace::fresh();
        let second = CallTrace::fresh();
        let request = ictl_protocol::Request::Screenshot { region: None };
        let (a, b) = tokio::join!(
            CALL_TRACE.scope(first.clone(), session.execute_mcp_request(&request, session.cancel.clone())),
            CALL_TRACE.scope(second.clone(), session.execute_mcp_request(&request, session.cancel.clone())),
        );
        assert!(matches!(a.unwrap(), ictl_protocol::Response::Image { .. }));
        assert!(matches!(b.unwrap(), ictl_protocol::Response::Image { .. }));
        assert_eq!(sent.load(Ordering::SeqCst), 2);
        assert_eq!(first.requests.load(Ordering::Relaxed), 1);
        assert_eq!(second.requests.load(Ordering::Relaxed), 1);
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn identical_queued_reads_share_one_device_call() {
        let (_gateway, session, sent, _dir) = fixture().await;
        let shot = |id: &str| json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_screenshot","args":{}});
        let (a, b, c) = tokio::join!(
            session.run_command(shot("shot-a"), session.cancel.clone()),
            session.run_command(shot("shot-b"), session.cancel.clone()),
            session.run_command(shot("shot-c"), session.cancel.clone()),
        );
        let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
        for result in [&a, &b, &c] {
            assert_eq!(result["kind"], "image");
            let links = result["traceLinks"].as_array().unwrap();
            assert_eq!(links.len(), 3);
            assert!(links.iter().all(|link| link["shared"] == true && link["ioTraceId"] == links[0]["traceId"]));
            assert_eq!(links[0]["role"], "owner");
            assert!(links[1..].iter().all(|link| link["role"] == "waiter"));
        }
        assert_ne!(a["operationId"], b["operationId"]);
        assert_ne!(b["operationId"], c["operationId"]);
        assert_eq!(sent.load(Ordering::SeqCst), 1, "identical reads must not each reach the device");
        assert!(session.shared_reads.lock().await.is_empty());
        // Once finished, the next read is a fresh device call; actions are never shared.
        session.run_command(shot("shot-d"), session.cancel.clone()).await.unwrap();
        let (x, y) = tokio::join!(
            session.run_command(tap("tap-x"), session.cancel.clone()),
            session.run_command(tap("tap-y"), session.cancel.clone()),
        );
        x.unwrap();
        y.unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 4);
        session.cancel.cancel();
    }

    #[tokio::test]
    async fn a_cancelled_waiter_does_not_fail_the_shared_read() {
        let (_gateway, session, sent, _dir) = fixture().await;
        let shot = |id: &str| json!({"deviceId":"android:fixture","requestId":id,"tool":"phone_screenshot","args":{}});
        let cancel = CancellationToken::new();
        let first = {
            let session = session.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { session.run_command(shot("first"), cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = {
            let session = session.clone();
            tokio::spawn(async move { session.run_command(shot("second"), session.cancel.clone()).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        assert_eq!(first.await.unwrap().unwrap_err().status, 409);
        assert_eq!(second.await.unwrap().unwrap()["kind"], "image");
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        session.cancel.cancel();
    }
    mod m6a_tests {
        include!("m6a_tests.rs");
    }
}

fn service_error_log(reply: &Value) -> String {
    if reply["ok"] == true { String::new() } else { " code=SERVICE_CALL_FAILED stage=service".into() }
}
#[cfg(test)]
mod p2_log_tests {
    use super::*;
    #[test]
    fn p2_service_log_never_includes_upstream_error_content() {
        let log =
            service_error_log(&json!({"ok":false,"error":"SECRET@example.com https://internal/SECRET?token=SECRET"}));
        assert!(!log.contains("SECRET"));
        assert!(log.contains("code="));
    }
}

#[cfg(test)]
mod embedded_tests {
    use super::*;
    use crate::{Embedded, EmbeddedConfig};
    use tower::ServiceExt;

    #[tokio::test]
    async fn attached_backend_answers_router_commands_and_detaches() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Arc::new(Auth::fixed(
            vec![Entry { name: "host".into(), token: "host-token".into(), role: Role::Owner, created: 0 }],
            8200,
        ));
        let embedded = Embedded::start(EmbeddedConfig {
            gateway: Config {
                token: String::new(),
                tokens_file: None,
                cookie_secure: false,
                port: 8200,
                origins: HashSet::from(["http://localhost:8200".into()]),
                public_url: None,
                runtime: dir.path().join("runtime"),
                web_dist: dir.path().join("dist"),
                ddi_url: None,
                apple: Default::default(),
            },
            model: Model::new(&HashMap::new()).unwrap(),
            auth,
            base_path: "/console".into(),
        })
        .await
        .unwrap();
        // Transport metadata comes from the host, preserving HTTPS without trusting proxy headers.
        let response = embedded
            .router()
            .oneshot(
                Request::post("/api/sessions")
                    .extension(http::uri::Scheme::HTTPS)
                    .header("host", "localhost:8200")
                    .header("authorization", "Bearer host-token")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"device":{"platform":"android","serialNumber":"relay","vendorId":1,"productId":1}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let registered: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert!(registered["relayUrl"].as_str().unwrap().starts_with("wss://localhost:8200/console/device/ws?"));
        let identity = json!({"platform":"android", "serialNumber":"android:local", "vendorId":1, "productId":1});
        let mut attachment = embedded.attach(identity.clone()).await.unwrap();
        let sid = attachment.session_id().to_owned();
        let token = attachment.session.token.clone();
        attachment.to_gateway.send(Frame::json(relay::HELLO, 0, &identity).encode().unwrap()).await.unwrap();
        let ready = Frame::decode(&attachment.from_gateway.recv().await.unwrap()).unwrap();
        assert_eq!(ready.kind, relay::EVENT);
        let router = embedded.router();
        let command = async {
            let response = router.oneshot(Request::post(format!("/api/sessions/{sid}/command"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"deviceId":"android:local","requestId":"local-button","tool":"phone_press_button","args":{"button":"home"}}).to_string())).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
            assert!(body.to_string().contains("in-memory-result"), "{body}");
        };
        let backend = async {
            let request = Frame::decode(&attachment.from_gateway.recv().await.unwrap()).unwrap();
            assert_eq!(request.kind, relay::REQUEST);
            assert_eq!(request.value().unwrap()["request"]["op"], "press_button");
            let result = Frame::json(
                relay::RESULT,
                request.request_id,
                &json!({"deviceId":"android:local", "result":{"kind":"text","text":"in-memory-result"}}),
            );
            attachment.to_gateway.send(result.encode().unwrap()).await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(command, backend);
        })
        .await
        .unwrap();
        attachment.detach().await;
        // Namespace ownership is released synchronously by explicit detach.
        let again = embedded.attach(identity).await.unwrap();
        assert_ne!(again.session_id(), sid);
        again.detach().await;
        embedded.close().await;
        assert!(
            embedded
                .attach(json!({"platform":"android", "serialNumber":"android:local", "vendorId":1, "productId":1}))
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
#[path = "embedded_access_tests.rs"]
mod embedded_access_tests;
