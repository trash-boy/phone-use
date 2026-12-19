mod routes;
mod scheduler;
mod transport;
#[cfg(test)]
use routes::dispatch;
use routes::handle;
#[cfg(test)]
pub(crate) mod boundary_tests;
mod fleet;
mod guide;
mod task_runs;
pub(crate) use task_runs::TaskTicket;
mod ledger;
mod limits;
use crate::{
    browser::BrowserController,
    commands::parse_command,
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
use phone_use_auth::same as equal;
use phone_use_auth::{Auth, Entry, Role, Scope, TokenStore, Verdict};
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

/// The source revision this gateway (and the page served with it) was built from (`PHONE_USE_BUILD_REVISION` at build
/// time; `dev` otherwise)
pub const BUILD: &str = match (option_env!("PHONE_USE_BUILD_REVISION"), option_env!("ICTL_BUILD_REVISION")) {
    (Some(v), _) | (None, Some(v)) => v,
    (None, None) => "dev",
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
    /// `PHONE_USE_DDI_URL`: a mirror of the developer disk image layout the fetch service may reach.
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
    task_runs: task_runs::TaskRuns,
    task_store: crate::tasks::TaskStore,
    limits: limits::Limits,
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
    receipt: crate::tasks::ReadReply,
    links: Arc<std::sync::Mutex<Vec<phone_use_protocol::TraceContext>>>,
}
#[derive(Default)]
struct Commands {
    cached: HashMap<String, CachedCommand>,
    order: VecDeque<String>,
    used: ledger::Ledger,
}
struct Job {
    links: Arc<std::sync::Mutex<Vec<phone_use_protocol::TraceContext>>>,
    trace: Arc<crate::mcp::CallTrace>,
    request: JobRequest,
    result: JobResult,
    cancel: CancellationToken,
    queued_at: Instant,
    deadline: Option<phone_use_protocol::ActionDeadline>,
    admission: Option<crate::control::Admission>,
}
// Observations remain usable during takeover, even though they need control admission
// because a daemon may unlock before reading. Other control operations are fenced.
fn mcp_changes_device(req: &phone_use_protocol::Request) -> bool {
    req.requires_control()
        && !matches!(
            req,
            phone_use_protocol::Request::Screenshot { .. }
                | phone_use_protocol::Request::ListElements { .. }
                | phone_use_protocol::Request::Observe { .. }
                | phone_use_protocol::Request::WaitFor { .. }
                | phone_use_protocol::Request::WaitForDisappearance { .. }
        )
}

enum CommandSource {
    Manual,
    Mcp,
    Task(crate::tasks::StepDispatch),
    Shared(crate::tasks::ReadReply),
}

enum JobRequest {
    Command(Value, CommandSource),
    Observe { include_elements: bool, frame_guard: Option<crate::browser::GuardedRead> },
    Preview,
}
impl JobRequest {
    /// Identical read-only captures share one device call: a second screenshot, observation or
    /// element list queued behind a slow one waits for its result instead of spending its own
    /// action budget in the queue.
    fn shared_key(&self) -> Option<String> {
        match self {
            Self::Command(_, CommandSource::Mcp) => None,
            Self::Command(_, CommandSource::Task(step)) if step.frame_guard.is_some() => None,
            Self::Observe { frame_guard: Some(_), .. } => None,
            Self::Command(request, _) => match serde_json::from_value::<phone_use_protocol::Request>(request.clone()) {
                Ok(
                    phone_use_protocol::Request::Screenshot { .. }
                    | phone_use_protocol::Request::Observe { .. }
                    | phone_use_protocol::Request::ListElements { .. },
                ) => Some(format!("command:{request}")),
                _ => None,
            },
            Self::Observe { include_elements, .. } => Some(format!("observe:{include_elements}")),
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
impl CapturedScreen {
    fn etag(revision: u64, fresh: bool) -> String {
        // An input can invalidate a capture before another frame is available.
        // Include that change so previously fresh metadata can no longer authorize it.
        let state = if fresh { "fresh" } else { "stale" };
        format!("\"frame-{revision}-{state}\"")
    }
    fn preview(&self) -> Value {
        let mut image = self.image.clone();
        image["frameAgeMs"] = json!(self.at.elapsed().as_millis() as u64);
        image["frameRevision"] = json!(self.revision);
        image["frameFresh"] = json!(self.fresh);
        image["frameETag"] = json!(Self::etag(self.revision, self.fresh));
        image
    }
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
    node_lease: AtomicBool,
    local_attached: bool,
    pub controller: OnceCell<BrowserController>,
    commands: Mutex<Commands>,
    limits: limits::Limits,
    pub(crate) control: crate::control::Control,
    jobs: mpsc::Sender<Job>,
    /// Queued or running shared reads by [`JobRequest::shared_key`].
    shared_reads: Mutex<HashMap<String, SharedRead>>,
    service_calls: Arc<Semaphore>,
    /// `wdaSign` runs for up to minutes: one per session, beside the other service calls.
    sign_calls: Arc<Semaphore>,
    latest_screen: Mutex<Option<CapturedScreen>>,
    last_card: std::sync::Mutex<Option<Value>>,
    preview_lock: Mutex<()>,
    attachments: crate::attachments::Attachments,
    close_lock: Mutex<bool>,
    close_reason: crate::heartbeat::CloseReason,
    mcp: Arc<crate::mcp::HttpMcpService>,
    pub(crate) mcp_activity: crate::mcp_activity::McpActivity,
    #[cfg(test)]
    test_observer: crate::mcp_activity::McpObserver,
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
/// Only the session's open descriptors own this data. The portable tempfile
/// fallback can unlink on a best-effort basis: verify before writing even one
/// byte, so an interrupted gateway never needs to find or reap old directories.
pub(crate) async fn anonymous_file(contents: Vec<u8>) -> std::io::Result<std::fs::File> {
    use std::{io::Write, os::unix::fs::MetadataExt};
    tokio::task::spawn_blocking(move || {
        let mut file = tempfile::tempfile()?;
        if file.metadata()?.nlink() != 0 {
            return Err(std::io::Error::other("Temporary file is not anonymous"));
        }
        file.write_all(&contents)?;
        Ok(file)
    })
    .await?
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
        let limits = limits::Limits::load()?;
        private_dir(&config.runtime).await?;
        let task_store = crate::tasks::TaskStore::open(&config.runtime).await?;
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
        let gateway = Arc::new_cyclic(|weak| Self {
            config,
            auth,
            base_path,
            model,
            registry: Mutex::new(Registry::default()),
            task_runs: Default::default(),
            task_store,
            limits,
            services,
            apple,
            mcp: crate::mcp::pool_service(weak.clone(), cancel.clone()),
            cancel,
        });
        // A single sweeper for idle sessions; never hold the registry or a
        // gateway reference while waiting for filesystem I/O.
        let weak = Arc::downgrade(&gateway);
        let shutdown = gateway.cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
                let Some(g) = weak.upgrade() else { break };
                let sessions = g.active_sessions().await;
                drop(g);
                for session in sessions {
                    if shutdown.is_cancelled() {
                        return;
                    }
                    session.attachments.expire_idle().await;
                }
            }
        });
        Ok(gateway)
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
        let sessions = self.active_sessions().await;
        // Each future has its own deadline. join_all retains stable display order
        // without making the wait proportional to the number of busy sessions.
        let mut devices = futures_util::future::join_all(sessions.iter().map(|s| s.fleet_card())).await;
        // Include queued starts even if the card still has no running task.
        let (epoch, registered) = self.task_runs.fleet_snapshot();
        for (session, card) in sessions.iter().zip(&mut devices) {
            card["taskRegistered"] = json!(registered.contains(&session.id));
        }
        json!({ "devices": devices, "taskEpoch": epoch.to_string(), "registeredTasks": registered.len() })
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
        if registry.sessions.len() >= self.limits.sessions {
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
        let token = phone_use_auth::new_token().map_err(|_| ApiError::unavailable("Could not issue credentials"))?;
        let approval_token =
            phone_use_auth::new_token().map_err(|_| ApiError::unavailable("Could not issue credentials"))?;
        let sid = id();
        let (jobs, receiver) = mpsc::channel(self.limits.queue);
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
            node_lease: AtomicBool::new(false),
            local_attached,
            controller: OnceCell::new(),
            attachments: Default::default(),
            commands: Mutex::new(Commands::default()),
            limits: self.limits,
            control: control.clone(),
            jobs,
            shared_reads: Mutex::new(HashMap::new()),
            service_calls: Services::limiter(),
            sign_calls: Arc::new(Semaphore::new(1)),
            latest_screen: Mutex::new(None),
            last_card: Default::default(),
            preview_lock: Mutex::new(()),
            close_lock: Mutex::new(false),
            close_reason: crate::heartbeat::CloseReason::default(),
            mcp: crate::mcp::session_service(weak.clone(), session_cancel),
            mcp_activity: crate::mcp_activity::McpActivity::new(control.clone()),
            #[cfg(test)]
            test_observer: Default::default(),
            tasks: TaskManager::with_store(self.task_store.clone(), namespace.clone()),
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
        // Session disconnects may have registered terminal receipts. Drain them
        // before dropping the runtime, even during the long storage retry delay.
        if self.task_store.flush().await.is_err() {
            eprintln!("event=task_history_shutdown_flush_failed pending=true");
        }
    }
}
impl Session {
    pub(crate) fn task_timeout(&self) -> Duration {
        self.limits.task_timeout
    }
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
        self.attachments.close().await;
        if let Some(g) = self.gateway.upgrade() {
            g.model.close_session(&self.id);
            let mut registry = g.registry.lock().await;
            registry.sessions.remove(&self.id);
            registry.owners.remove(&self.namespace);
        }
        *self.commands.lock().await = Commands::default();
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
    /// Validate actual evidence only when a read can restore control. Normal
    /// streaming and status polls should not incur an extra image decode.
    async fn valid_observation(&self, request: Option<&phone_use_protocol::Request>, value: &Value) -> bool {
        use base64::Engine;
        use phone_use_protocol::Request;
        let observation;
        let encoded = match request {
            Some(Request::Screenshot { .. }) if value["kind"] == "image" => value["jpeg_base64"].as_str(),
            Some(Request::ListElements { max_age_ms: 0, .. }) => {
                return value["kind"] == "text"
                    && (value["text"].as_str().is_some_and(|s| !s.trim().is_empty())
                        || (value["data"]["type"] == "elements"
                            && value["data"]["elements"].as_array().is_some_and(|items| !items.is_empty())));
            }
            Some(Request::Observe { .. }) | None => {
                let screen = if request.is_some() {
                    let Some(v) = value["text"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
                        return false;
                    };
                    observation = v;
                    &observation
                } else {
                    value
                };
                if screen["deviceId"] != self.device.serial_number {
                    return false;
                }
                screen["imageBase64"].as_str()
            }
            _ => return false,
        };
        let Some(encoded) = encoded.filter(|s| !s.is_empty()).map(str::to_owned) else { return false };
        tokio::task::spawn_blocking(move || {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else { return false };
            image::guess_format(&bytes).is_ok_and(|format| crate::attachments::valid_image(&bytes, format))
        })
        .await
        .unwrap_or(false)
    }
    #[cfg(test)]
    /// Execute a validated MCP request through the same admission, job queue, MJPEG pause,
    /// and preview cache lifecycle as manual/browser control.
    pub(crate) async fn execute_mcp_request(
        &self,
        req: &phone_use_protocol::Request,
        cancel: CancellationToken,
    ) -> Result<phone_use_protocol::Response> {
        self.execute_mcp_for(req, cancel, &self.test_observer).await
    }
    pub(crate) async fn execute_mcp_for(
        &self,
        req: &phone_use_protocol::Request,
        cancel: CancellationToken,
        observer: &crate::mcp_activity::McpObserver,
    ) -> Result<phone_use_protocol::Response> {
        if mcp_changes_device(req)
            && let Some(message) = self.mcp_activity.action_blocked().await
        {
            return Ok(phone_use_protocol::Response::error(message)
                .with_failure(phone_use_protocol::Delivery::NotSent, phone_use_protocol::FailureStage::Preflight));
        }
        let entered = Instant::now();
        let deadline = req
            .requires_control()
            .then(phone_use_protocol::ActionDeadline::admit)
            .transpose()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        let admission = if req.requires_control() { Some(self.control.manual_for(true)?) } else { None };
        if mcp_changes_device(req)
            && crate::mcp::CALL_CONTROL
                .try_with(|intent| {
                    !intent.as_ref().zip(admission.as_ref()).is_some_and(|(grant, permit)| grant.valid_for(permit))
                })
                .unwrap_or(false)
        {
            return Ok(phone_use_protocol::Response::error("MCP call control generation revoked; input not sent")
                .with_failure(phone_use_protocol::Delivery::NotSent, phone_use_protocol::FailureStage::Preflight));
        }
        let (handback, needs_evidence) = self.mcp_activity.handback(observer).await;
        if needs_evidence && mcp_changes_device(req) {
            return Ok(phone_use_protocol::Response::error(
                "Observe the device in this MCP conversation after handback; input not sent",
            )
            .with_failure(phone_use_protocol::Delivery::NotSent, phone_use_protocol::FailureStage::Preflight));
        }
        let stamp = self.control.fence().observation();
        let mut fresh_request = req.clone();
        let needs_observation = needs_evidence || self.mcp_activity.needs_reobserve().await;
        if needs_observation && let phone_use_protocol::Request::ListElements { max_age_ms, .. } = &mut fresh_request {
            *max_age_ms = 0;
        }
        let request_value =
            serde_json::to_value(&fresh_request).map_err(|_| ApiError::new(400, "Invalid MCP request"))?;
        let (sender, _admission) = self
            .enqueue(Job {
                links: Default::default(),
                trace: crate::mcp::CallTrace::capture(),
                request: JobRequest::Command(request_value, CommandSource::Mcp),
                result: watch::channel(None).0,
                cancel: cancel.clone(),
                queued_at: entered,
                deadline,
                admission,
            })
            .await?;
        let receiver = sender.subscribe();
        let output = self.wait_result(receiver, cancel.clone()).await?;
        let fresh = needs_observation && self.valid_observation(Some(&fresh_request), &output.value).await;
        let response =
            serde_json::from_value(output.value).map_err(|_| ApiError::unavailable("Invalid device response"))?;
        if fresh {
            self.mcp_activity.observed_by_mcp(stamp, handback, observer, &cancel).await;
        }
        Ok(response)
    }
    pub async fn screen(&self, cancel: CancellationToken) -> Result<Value> {
        let entered = Instant::now();
        let deadline = phone_use_protocol::ActionDeadline::admit()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.screen_admitted(cancel, None, entered, deadline, true, None).await.map(|output| output.value)
    }
    pub(crate) async fn task_screen(
        &self,
        cancel: CancellationToken,
        lease: &crate::control::TaskLease,
        include_elements: bool,
        frame_guard: Option<crate::browser::GuardedRead>,
    ) -> Result<Output> {
        let entered = Instant::now();
        let deadline = phone_use_protocol::ActionDeadline::admit()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.screen_admitted(cancel, Some(lease), entered, deadline, include_elements, frame_guard).await
    }
    async fn screen_admitted(
        &self,
        cancel: CancellationToken,
        task: Option<&crate::control::TaskLease>,
        queued_at: Instant,
        deadline: phone_use_protocol::ActionDeadline,
        include_elements: bool,
        frame_guard: Option<crate::browser::GuardedRead>,
    ) -> Result<Output> {
        let admission = Some(match task {
            Some(task) => self.control.task_read(task)?,
            None => self.manual_admission()?,
        });
        let (sender, _admission) = self
            .enqueue(Job {
                links: Default::default(),
                trace: crate::mcp::CallTrace::capture(),
                request: JobRequest::Observe { include_elements, frame_guard },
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
        let deadline = phone_use_protocol::ActionDeadline::admit()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.preview_at(entered, deadline).await
    }
    async fn preview_at(&self, queued_at: Instant, deadline: phone_use_protocol::ActionDeadline) -> Result<Value> {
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
            return Ok(frame.preview());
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
    /// Check the tag and copy the bytes under one lock. Fleet reads must never
    /// trigger a new screen capture, even for an unconditional legacy request.
    async fn cached_frame(&self, expected: Option<&str>) -> Result<(Arc<[u8]>, String)> {
        let cached = self.latest_screen.lock().await;
        let Some(frame) = cached.as_ref() else {
            return Err(ApiError::new(if expected.is_some() { 412 } else { 404 }, "No captured screen"));
        };
        let etag = CapturedScreen::etag(frame.revision, frame.fresh);
        if expected.is_some_and(|tag| tag != etag) {
            return Err(ApiError::new(412, "Preview changed; fetch a new preview"));
        }
        let bytes = frame.jpeg.clone().ok_or_else(|| ApiError::new(404, "No captured screen"))?;
        Ok((bytes, etag))
    }
    async fn cached_preview(&self) -> Value {
        self.latest_screen.lock().await.as_ref().map(CapturedScreen::preview).unwrap_or(Value::Null)
    }
    async fn cache_screen(&self, image: Value, jpeg: Option<Arc<[u8]>>) -> u64 {
        let mut cached = self.latest_screen.lock().await;
        let revision = cached.as_ref().map_or(1, |f| f.revision + 1);
        *cached = Some(CapturedScreen { revision, at: Instant::now(), fresh: true, image, jpeg });
        revision
    }

    /// One device for the fleet console: identity, state, the task with only its latest steps, pending MCP takeover
    /// and recent MCP calls, and whether a captured frame exists (read with `frame.jpg`, never captured for it).
    async fn fleet_card(&self) -> Value {
        // A checkpoint can hold the task lock across fsync. Never wait on it (or
        // another session lock) for a full UI polling interval. The cache is
        // scoped to this session, not the device, and contains no image bytes.
        if let Ok(card) = tokio::time::timeout(Duration::from_millis(40), self.live_fleet_card()).await {
            *self.last_card.lock().unwrap() = Some(card.clone());
            return card;
        }
        let mut card = self.last_card.lock().unwrap().clone().unwrap_or_else(|| {
            json!({
                "id":self.id, "deviceId":self.device.serial_number, "platform":self.device.platform,
                "productName":self.product_name(), "localAttached":self.local_attached,
                "task":null, "frameRevision":null, "mcpActivity":{"events":[]}
            })
        });
        card["state"] = json!("stale");
        card["stale"] = json!(true);
        card["ready"] = json!(false);
        card["busy"] = json!(true);
        card["frameAgeMs"] = Value::Null;
        card["frameFresh"] = json!(false);
        // Do not offer stale confirmations or takeover requests as live controls.
        if let Some(task) = card["task"].as_object_mut() {
            task.remove("confirmation");
        }
        card["mcpActivity"]["takeover"] = Value::Null;
        card
    }
    async fn live_fleet_card(&self) -> Value {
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
        let frame =
            self.latest_screen.lock().await.as_ref().and_then(|f| f.jpeg.as_ref().map(|_| (f.at, f.revision, f.fresh)));
        json!({
            "id": self.id,
            "deviceId": self.device.serial_number,
            "localAttached": self.local_attached,
            "platform": self.device.platform,
            "productName": self.product_name(),
            "state": summary.state,
            "ready": summary.ready,
            "stale": false,
            "busy": summary.busy,
            "task": task,
            "mcpActivity": mcp,
            "frameAgeMs": frame.map(|(at, _, _)| at.elapsed().as_millis() as u64),
            "frameRevision": frame.map(|(_, revision, _)| revision),
            "frameETag": frame.map(|(_, revision, fresh)| CapturedScreen::etag(revision, fresh)),
            "frameFresh": frame.is_some_and(|(_, _, fresh)| fresh),
        })
    }
    /// The device's name: from its hello when that named it, else from its USB descriptor.
    pub fn product_name(&self) -> Option<String> {
        self.hello_name.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| self.device.product_name.clone())
    }
    async fn snapshot(&self) -> Value {
        let device = match self.controller.get() {
            Some(c) => c.snapshot(),
            None => {
                json!({"ready":false,"daemon":null,"setup":{"state":"idle","transcript":"","exitCode":null},"device":null})
            }
        };
        let epoch = self.gateway.upgrade().map(|g| g.task_runs.snapshot().0);
        let (task, target) = self.tasks.snapshot_with_target().await;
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
            "task": task,
            "messageContext": epoch.map(|epoch| target.wire(&self.id, epoch)),
            "conversation": self.tasks.conversation().await,
            "mcpActivity": self.mcp_activity.snapshot().await
        })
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
