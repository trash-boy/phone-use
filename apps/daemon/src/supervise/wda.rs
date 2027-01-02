//! WebDriverAgent background launch, stall detection, recovery, and device log streaming.

use std::sync::Arc;
use std::time::Duration;

use phone_use_ios_device::{Device, DeviceError, LogStream, Tunnel};
use phone_use_ios_wda::{WdaClient, WdaError, WdaRunner, http::DeviceTransport};

#[cfg(feature = "ios-signing")]
use crate::core::DeviceProfile;
use crate::core::{Daemon, Inner};
use crate::detached;
use crate::machine::DeviceState;
use crate::notify::Event;

use super::{ensure_ddi, then_wake};
use phone_use_execution::wda_supervisor::Phase;

/// 正常 2～10 秒就绪。手机重启后未授权 automation 时，testmanagerd 握手每次卡 30 秒、要重试一两次，
/// 60 秒常常等不到 runner 启动，也就认不出「需要输入密码」
const WDA_START_TIMEOUT: Duration = Duration::from_secs(120);
/// Waiting for the “Enable UI Automation” passcode: how long one launch waits for the prompt to come up. The prompt
/// stays about 45 s and only some launches show it, so short attempts close together keep it on the phone most of
/// the time (it was up for about 45 s in every 3 minutes, and the user had to catch it). A launch that shows it
/// waits for the passcode as long as the prompt stays
const PIN_ATTEMPT: Duration = Duration::from_secs(25);

/// 接上已在运行的后台 WDA 时等 `/status` 的时限。它本该马上应答，等不到就当它坏了，下一次重新启动
const ADOPT_TIMEOUT: Duration = Duration::from_secs(15);

/// 这次的 WDA 是怎么来的（守护进程总在后台启动它、不持有 XCTest 会话，见 [`crate::detached`]）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Detached {
    /// 之前后台启动的、还在运行，直接接上
    Adopted(u64),
    /// 这次后台启动的
    Launched(u64),
}

impl Detached {
    fn pid(self) -> u64 {
        match self {
            Self::Adopted(p) | Self::Launched(p) => p,
        }
    }
}

/// 后台启动 WDA 的结果
pub(crate) enum StartOutcome {
    Ready {
        runner: WdaRunner,
        client: Box<WdaClient<DeviceTransport>>,
        mounted: Option<String>,
        /// 后台 WDA 是接上的还是新启动的
        detached: Detached,
        /// 它的可执行文件和启动时间（手机说的），记进接管记录作创建身份
        proof: Box<Proof>,
    },
    Wireless(WdaRunner, Box<WdaClient<DeviceTransport>>),
    NeedsSigning,
    NeedsUnlock,
    /// 开发者镜像没准备好。`mount_failed`：是挂载这一步失败（才可能是缓存坏了）；
    /// 建隧道、查询、下载失败都是 false
    Ddi {
        error: String,
        mount_failed: bool,
    },
    Wda(WdaError),
    /// 后台启动：手机拒绝后台启动 WDA（多半是证书被吊销或还没信任开发者）。和 XCTest 会话启动时的
    /// `unexpected response` 一样处理：查证书，有问题就自动重签
    Refused(String),
}

impl Daemon {
    /// Wi-Fi can reach an already running WDA without a USB CoreDeviceProxy tunnel.
    /// Do not launch, change its bind address, or claim ownership of its process.
    pub(super) async fn attach_wifi_wda(&self, g: &mut Inner, device: &Device) -> bool {
        let probe = WdaRunner::attach(device.provider(), Duration::ZERO, None);
        let Ok(Ok((runner, client))) = tokio::time::timeout(Duration::from_secs(3), probe).await else {
            return false;
        };
        // A reachable external runner starts a fresh generation without spending a local
        // crash retry. Keep input gated until the normal status and XCTest checks pass.
        g.ios.wda_supervisor.replaced();
        if !g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()) {
            return false; // Stopped during shutdown.
        }
        self.install_wda(g, runner, client);
        true
    }

    fn install_wda(&self, g: &mut Inner, runner: WdaRunner, mut client: WdaClient<DeviceTransport>) {
        crate::diagnostics::lock(&self.diagnostics).set_runner(runner.diagnostics());
        client.capture_policy(self.cfg.capture_policy == crate::config::CapturePolicy::BoundedRemote, self.cfg.low_latency);
        client.fast_stream();
        g.ios.runner = Some(runner);
        g.ios.wda = Some(client);
    }

    /// 按客户端记录的连续无应答或长请求后的失败短探测判断是否需恢复。
    /// 尚未判定时再探测一次；正常回答或远端错误都表明仍有响应，会清零计数。
    pub(super) async fn xctest_stalled(&self, g: &mut Inner) -> bool {
        let Some(w) = g.ios.wda.as_ref() else { return false };
        if !w.stalled()
            && let Err(e) = w.xctest_responsive().await
            && e.no_answer()
        {
            tracing::debug!(
                "{}",
                phone_use_l10n::log_trf!(
                    "WDA 经 XCTest 的探测没有应答：{e}",
                    "WDA did not answer a probe that goes through XCTest: {e}"
                )
            );
        }
        w.stalled()
    }

    /// WDA 卡死（[`WdaClient::stalled`]）：丢掉会话，重新启动。巡检和每个工具请求开头都会检查：
    /// 工具调用接连不断时巡检抢不到设备，不能只靠它
    pub(crate) async fn restart_stalled_wda(&self, g: &mut Inner) {
        let Some(reason) = g.ios.wda.as_ref().and_then(|w| w.stall_reason()) else { return };
        crate::diagnostics::lock(&self.diagnostics).stop(phone_use_ios_wda::diagnostics::StopReason::HealthRestart);
        let why = reason.describe();
        // 请求入口也会走这里，未必刚检查过 /status，不宣称它此刻正常。
        self.log.log(&phone_use_l10n::log_trf!(
            "WDA 卡死判定：{why}，重新启动 WDA",
            "WDA is considered stuck: {why}; restarting WDA"
        ));
        // 后台启动的那个不能再接上：忘掉它，重新后台启动时会先结束它
        if g.current_transport() != Some(phone_use_protocol::TransportKind::Wifi) {
            self.forget_detached_here(g);
        }
        self.update_display(g, None).await;
        self.wda_lost(g, &why);
        self.drop_session(g).await;
    }

    /// Forgets the background WDA recorded for the device in use (it didn't answer): the next background launch
    /// replaces it
    pub(crate) fn forget_detached_here(&self, g: &mut Inner) {
        let Some(udid) = g.ios.device.as_ref().filter(|d| !d.is_remote_pairing()).map(|d| d.udid.clone()) else { return };
        if let Err(e) = crate::adopt::remove(&self.cfg.adopt_dir(), &udid) {
            tracing::warn!("removing the background WDA record of {udid} failed: {e}");
        }
        if g.persisted.forget_detached(&udid, None) {
            g.persisted.save(&self.cfg.state_file());
        }
    }

    /// The background WDA on `udid` that may be attached to (docs/dev/multi-instance-plan.md 4.6): the shared record's
    /// process, launched as this version does, of the bundle this instance uses, not to be ended (an explicit stop
    /// that failed, or an intent of another instance that still matches). An older version's record in state.json is
    /// moved over first, when the device has no newer one. `None`: launched anew, which ends whatever runs
    fn adoptable(&self, g: &mut Inner, udid: &str, bundle: &str) -> Option<crate::adopt::Record> {
        use crate::adopt::{self, Record};
        let dir = self.cfg.adopt_dir();
        let mut record = adopt::read(&dir, udid).unwrap_or_else(|e| {
            tracing::warn!("reading the background WDA record of {udid} failed: {e}");
            None
        });
        if record.is_none()
            && let Some(pid) = g.persisted.adoptable_for(udid)
        {
            let old = Record {
                pid,
                bundle: bundle.to_owned(),
                team: g.persisted.team_id.clone(),
                executable: None,
                started: None,
                loopback: true,
                owner_id: self.cfg.instance_id.clone(),
                generation: 0,
                cleanup_pending: false,
            };
            record = adopt::write(&dir, udid, old).ok();
        }
        let record = adopt::consume_intents(&dir, udid, record).unwrap_or_else(|e| {
            tracing::warn!("consuming the cleanup intents of {udid} failed: {e}");
            None
        });
        let r = record?;
        if r.cleanup_pending {
            self.log.log(&phone_use_l10n::log_trf!(
                "手机上的后台 WDA（进程 {}）之前该结束而没结束：重新启动它",
                "The background WDA on the phone (pid {}) was to be ended and wasn't: launching it again",
                r.pid
            ));
            return None;
        }
        // without its creation identity (an older version's record, moved over) it isn't attached to: launched anew,
        // listening on the phone's loopback only
        (r.adoptable() && r.bundle == bundle).then_some(r)
    }

    /// This instance never signed WDA for itself (a new instance, first controlling a device another one used,
    /// docs/dev/multi-instance-plan.md 4.6): the WDA recorded on the device is taken over when it is this host's: the
    /// app is installed, its profile on the phone is signed with a certificate whose key is in the shared account,
    /// and the record isn't to be cleaned up. Then its bundle becomes this instance's, and the usual start attaches to
    /// it (or launches it again). Otherwise nothing changes: the device needs signing for this instance, as before.
    /// Returns the bundle taken over
    #[cfg(feature = "ios-signing")]
    pub(super) async fn take_over_wda(&self, g: &mut Inner, device: &Device) -> Option<String> {
        let r = crate::adopt::read(&self.cfg.adopt_dir(), &device.udid).ok().flatten()?;
        if !r.adoptable() {
            return None;
        }
        let installed = device.list_apps(false).await.ok()?.iter().any(|a| a.bundle_id == r.bundle);
        if !installed {
            return None;
        }
        let before = (g.persisted.wda_bundle.take(), g.persisted.team_id.take());
        g.persisted.wda_bundle = Some(r.bundle.clone());
        g.persisted.team_id = r.team.clone();
        self.refresh_device_profile(g).await;
        let ours = matches!(g.ios.dev.device_profile, DeviceProfile::Expires(_))
            && g.ios.dev.wda_signed_elsewhere == Some(false);
        if !ours {
            (g.persisted.wda_bundle, g.persisted.team_id) = before;
            g.ios.dev.device_profile = DeviceProfile::NotChecked;
            g.ios.dev.wda_signed_elsewhere = None;
            return None;
        }
        g.persisted.save(&self.cfg.state_file());
        self.log.log(&phone_use_l10n::log_trf!(
            "接手这台设备上已装的 WDA（{}，本机账号签的），不用重新签名",
            "Took over the WDA installed on this device ({}, signed by this host's account), no signing needed",
            r.bundle
        ));
        Some(r.bundle)
    }

    /// A signing-free build can launch an installed WDA without an Apple ID or local certificate keys.
    #[cfg(not(feature = "ios-signing"))]
    pub(super) async fn take_over_wda(&self, g: &mut Inner, device: &Device) -> Option<String> {
        let apps = device.list_apps(false).await.ok()?;
        let record = crate::adopt::read(&self.cfg.adopt_dir(), &device.udid).ok().flatten();
        let bundle = installed_wda_bundle(&apps, record.as_ref().filter(|r| r.adoptable()).map(|r| r.bundle.as_str()))?;
        g.persisted.team_id = record.filter(|r| r.bundle == bundle).and_then(|r| r.team);
        g.persisted.wda_bundle = Some(bundle.clone());
        self.refresh_device_profile(g).await;
        g.persisted.save(&self.cfg.state_file());
        Some(bundle)
    }

    /// The background WDA launched on or attached to on `udid`, recorded for whoever controls the device next. The
    /// default instance also writes it where 0.3.2 looks (state.json), so a downgrade still ends it
    fn record_adopt(&self, g: &mut Inner, udid: &str, pid: u64, proof: Proof) {
        let Some(bundle) = g.persisted.wda_bundle.clone() else { return };
        let r = crate::adopt::Record {
            pid,
            bundle,
            team: g.persisted.team_id.clone(),
            executable: proof.executable,
            started: proof.started,
            loopback: true,
            owner_id: self.cfg.instance_id.clone(),
            generation: 0,
            cleanup_pending: false,
        };
        if let Err(e) = crate::adopt::write(&self.cfg.adopt_dir(), udid, r) {
            tracing::warn!("writing the background WDA record of {udid} failed: {e}");
        }
        if self.cfg.instance.is_none() && g.persisted.record_detached(udid, pid) {
            g.persisted.save(&self.cfg.state_file());
        }
    }

    /// Keep an active view and finger through the same transient status misses as the runner.
    pub(crate) async fn confirm_wda_loss(&self, g: &mut Inner, runner_alive: bool) -> bool {
        if runner_alive && !g.ios.wda_misses.hit() {
            return false;
        }
        self.update_display(g, None).await;
        self.wda_lost(g, "WDA process exited or health failed");
        true
    }

    pub(crate) fn wda_supervisor_status(&self, g: &Inner) -> serde_json::Value {
        let s = &g.ios.wda_supervisor;
        serde_json::json!({"phase":s.phase().as_str(), "revision":s.revision(), "generation":s.generation(),
            "attempt":s.attempts(), "maxRestarts":phone_use_execution::wda_supervisor::MAX_RESTARTS,
            "reason":s.reason(), "retryInMs":s.due().map(|at| at.saturating_duration_since(tokio::time::Instant::now()).as_millis() as u64)})
    }

    fn invalidate_wda(&self, g: &mut Inner) {
        use phone_use_execution::control::ControlPhase;
        let state = self.tasks.fence.snapshot();
        let same_loss = g
            .ios
            .pending_wda_read
            .as_ref()
            .is_some_and(|(id, generation)| g.current_id() == Some(id.as_str()) && *generation == state.generation);
        let idle = state.in_flight == 0 && !self.tasks.fence.contact_held() && self.tasks.active().is_none();
        g.ios.pending_wda_read = match state.phase {
            ControlPhase::ActorOwned if idle => g.current_id().map(|id| (id.to_owned(), state.generation)),
            ControlPhase::Reobserving if idle && same_loss => g.ios.pending_wda_read.take(),
            _ => None,
        };
        self.tasks.fence.backend_lost();
        g.ios.dev.core.invalidate();
        g.ios.dev.settled_frame = None;
        g.elements_cache = None;
    }

    #[cfg(any(feature = "ios-signing", test))]
    pub(crate) fn wda_replaced(&self, g: &mut Inner) {
        g.ios.wda_supervisor.replaced();
        self.invalidate_wda(g);
    }

    pub(crate) fn health_loss(&self, g: &mut Inner, confirmed: bool) {
        if confirmed {
            self.wda_lost(g, "WDA health probe failed");
        }
    }

    pub(crate) fn wda_lost(&self, g: &mut Inner, reason: &str) {
        let before = g.ios.wda_supervisor.revision();
        g.ios.wda_supervisor.lost(tokio::time::Instant::now(), reason);
        if g.ios.wda_supervisor.revision() != before {
            self.invalidate_wda(g);
            let state = if g.ios.wda_supervisor.phase() == Phase::Failed {
                DeviceState::WdaFailed { last_error: reason.into() }
            } else {
                DeviceState::WdaStarting { last_error: Some(reason.into()) }
            };
            self.set_state(g, state);
            // The 10s maintenance interval must not stretch the 1/2/4s retry schedule.
            if let Some(due) = g.ios.wda_supervisor.due() {
                let wake = self.wake.clone();
                tokio::spawn(async move {
                    tokio::time::sleep_until(due).await;
                    wake.notify_one();
                });
            }
        }
    }

    /// 在后台启动 WDA：挂开发者镜像（单独开一条隧道，用完关掉）→ 启动 runner 等就绪。
    /// 启动与探测合计最多 2 分钟；worker 不持设备锁，WDA 依赖写入在恢复期间拒绝。
    pub(super) fn spawn_start(&self, g: &mut Inner, device: Device, bundle: String) {
        if g.ios.starting.is_some() {
            return;
        }
        let Ok(lease) = crate::maintenance::shared() else { return };
        if !g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()) {
            return;
        }
        // 正在等密码、等解锁时保持这个状态，免得每次重试都在两个状态间来回切、刷日志
        let waiting_pin = g.state == DeviceState::NeedsAutomationPin;
        if !matches!(g.state, DeviceState::NeedsAutomationPin | DeviceState::NeedsUnlock) {
            self.set_state(g, DeviceState::WdaStarting { last_error: None });
        }
        let start_timeout = if waiting_pin { PIN_ATTEMPT } else { WDA_START_TIMEOUT };
        // A human Retry from the passcode state uses the shorter prompt attempt.
        if !waiting_pin && !device.is_remote_pairing() {
            self.log.log(phone_use_l10n::log_tr!(
                "启动 WDA（后台启动，不持有 XCTest 会话）",
                "Starting WDA (launched in the background, no XCTest session)"
            ));
        }
        let known = if device.is_remote_pairing() { None } else { self.adoptable(g, &device.udid, &bundle) };
        if known.is_none()
            && let Some(pid) = g.persisted.detached_for(&device.udid)
            && g.persisted.adoptable_for(&device.udid).is_none()
        {
            self.log.log(&phone_use_l10n::log_trf!(
                "手机上的后台 WDA（进程 {pid}）是旧版本启动的，对手机的所有网卡开放：重新启动，只听手机本机",
                "The background WDA on the phone (pid {pid}) was launched by an older version and listens on every interface of the phone: launching it again, listening on the phone's loopback only"
            ));
        }
        let legacy = phone_use_ios_device::ddi::legacy(g.info.as_ref().map_or(0, |i| i.major_version()));
        let (cache, url, user_dir) =
            (self.cfg.ddi_cache_for(legacy), self.cfg.ddi_url.clone(), self.cfg.ddi_dir.clone());
        let wake = self.wake.clone();
        g.ios.starting = Some(tokio::task::spawn_local(then_wake(wake, async move {
            let _lease = lease;
            tokio::time::timeout(phone_use_execution::wda_supervisor::LAUNCH_TIMEOUT, async move {
            if device.is_remote_pairing() {
                // Keep XCTest, the HTTP client and MJPEG on the same authenticated
                // interface. An attached runner never enters the USB adoption registry.
                let prepare = async {
                    let mut t = device.open_tunnel().await.map_err(|e| (e, false))?;
                    let mounted = ensure_ddi(&device, &mut t, legacy, &cache, &url, user_dir.as_deref()).await;
                    t.close().await;
                    if mounted?.is_some() {
                        device.reset_remote_tunnel().await;
                        device.open_tunnel().await.map_err(|e| (e, false))?.close().await;
                    }
                    Ok(())
                };
                match prepare.await {
                    Ok(()) => (),
                    Err((DeviceError::PasswordProtected, _)) => return StartOutcome::NeedsUnlock,
                    Err((e, mount_failed)) => return StartOutcome::Ddi { error: e.to_string(), mount_failed },
                }
                let attach = WdaRunner::attach(device.provider(), Duration::ZERO, None);
                if let Ok(Ok((runner, client))) = tokio::time::timeout(Duration::from_secs(3), attach).await {
                    return StartOutcome::Wireless(runner, Box::new(client));
                }
                let apps = match device.list_apps(false).await {
                    Ok(apps) => apps,
                    Err(e) => return StartOutcome::Wda(WdaError::Unavailable(e.to_string().into())),
                };
                let Some(bundle) = installed_wda_bundle(&apps, Some(&bundle)) else {
                    return StartOutcome::NeedsSigning;
                };
                return match Box::pin(WdaRunner::start(device.provider(), &bundle, start_timeout)).await {
                    Ok((runner, client)) => StartOutcome::Wireless(runner, Box::new(client)),
                    Err(e) => StartOutcome::Wda(e),
                };
            }
            // 手机重启后开发者镜像可能掉了；已挂载时只是一次查询。错误带上「是不是挂载这一步」。
            // 镜像好了再在同一条隧道上处理后台 WDA（见 prepare_detached）
            // 挂上的镜像版本、后台 WDA 的处理结果、启动前打开的系统日志流
            type Ready = (Option<String>, Result<(Detached, Proof), DeviceError>, Option<LogStream>);
            let ddi: Result<Ready, (DeviceError, bool)> = async {
                let mut t = device.open_tunnel().await.map_err(|e| (e, false))?;
                let r = ensure_ddi(&device, &mut t, legacy, &cache, &url, user_dir.as_deref()).await;
                let r = match r {
                    Ok(m) => {
                        if m.is_some() {
                            // a tunnel opened before the image was mounted doesn't list its services
                            // (dtservicehub): a new one, so WDA starts on the first attempt
                            t.close().await;
                            t = device.open_tunnel().await.map_err(|e| (e, false))?;
                        }
                        // 后台启动前先开系统日志流：认「Enable UI Automation」密码框靠它（见 WdaRunner::attach）
                        let log = open_log(&device).await;
                        Ok((m, prepare_detached(&mut t, known, &bundle).await, log))
                    }
                    Err(e) => Err(e),
                };
                t.close().await;
                r
            }
            .await;
            let (mounted, prepared, log) = match ddi {
                Ok(v) => v,
                Err((DeviceError::PasswordProtected, _)) => return StartOutcome::NeedsUnlock,
                Err((e, mount_failed)) => return StartOutcome::Ddi { error: e.to_string(), mount_failed },
            };
            let (prepared, proof) = match prepared {
                Ok(p) => p,
                Err(e @ DeviceError::LaunchRefused(_)) => {
                    return StartOutcome::Refused(phone_use_l10n::trf!(
                        "后台启动 WDA 失败：{e}（第一次在这台设备上装 WDA 的：到 设置 → 通用 → VPN 与设备管理 里信任你的 Apple ID 开发者；已经信任过的，多半是签名证书被吊销了：运行 phone-use sign 重签这台）",
                        "Launching WDA in the background failed: {e} (first WDA install on this device: trust your Apple ID developer under Settings → General → VPN & Device Management; already trusted: the signing certificate was most likely revoked, run phone-use sign to re-sign this device)"
                    ));
                }
                Err(e) => {
                    return StartOutcome::Wda(WdaError::StartFailed(phone_use_l10n::textf!(
                        "后台启动 WDA 失败：{e}",
                        "Launching WDA in the background failed: {e}"
                    )));
                }
            };
            let started = match prepared {
                Detached::Adopted(_) => WdaRunner::attach(device.provider(), ADOPT_TIMEOUT, None).await,
                Detached::Launched(_) => WdaRunner::attach(device.provider(), start_timeout, log).await,
            };
            match started {
                Ok((runner, client)) => StartOutcome::Ready {
                    runner,
                    client: Box::new(client),
                    mounted,
                    detached: prepared,
                    proof: Box::new(proof),
                },
                // still waiting for the passcode; this launch just didn't bring the prompt up: try again soon
                Err(WdaError::NotReadyInTime(_)) if waiting_pin => StartOutcome::Wda(WdaError::NeedsAutomationPin),
                Err(e) => StartOutcome::Wda(e),
            }
            }).await.unwrap_or_else(|_| StartOutcome::Wda(WdaError::StartFailed("WDA startup timed out".into())))
        })));
    }

    /// 后台启动做完了就收结果
    pub(super) async fn poll_start(self: &Arc<Self>, g: &mut Inner) {
        if !g.ios.starting.as_ref().is_some_and(|h| h.is_finished()) {
            return;
        }
        let h = g.ios.starting.take().expect("刚检查过");
        let outcome = h.await.unwrap_or_else(|e| {
            StartOutcome::Wda(WdaError::StartFailed(phone_use_l10n::textf!(
                "启动任务异常：{e}",
                "Start task failed: {e}"
            )))
        });
        // 后台启动被拒绝和 XCTest 会话启动被拒绝（unexpected response）走同一条路：记失败，查证书
        if !matches!(&outcome, StartOutcome::Wireless(..)) && let Some(device) = &g.ios.device {
            device.reset_remote_tunnel().await;
        }
        match outcome {
            StartOutcome::Wireless(runner, client) => {
                g.ios.dev.ddi_failures = 0;
                self.install_wda(g, runner, *client);
            }
            StartOutcome::NeedsSigning => {
                // The saved bundle may belong to a different phone. Only an install,
                // explicit Retry or a new connection should trigger another lookup.
                g.ios.wda_supervisor.needs_human(DeviceState::NeedsSigning.describe());
                self.set_state(g, DeviceState::NeedsSigning);
            }
            StartOutcome::Ready { runner, client, mounted, detached, proof } => {
                if let Some(v) = mounted {
                    self.log.log(&phone_use_l10n::log_trf!("开发者镜像已挂载 {v}", "Developer disk image mounted {v}"));
                }
                match detached {
                    Detached::Adopted(pid) => self.log.log(&phone_use_l10n::log_trf!(
                        "接上手机上已在运行的后台 WDA（进程 {pid}），没有重新启动",
                        "Attached to the background WDA already running on the phone (pid {pid}) without restarting it"
                    )),
                    Detached::Launched(pid) => self.log.log(&phone_use_l10n::log_trf!(
                        "已在后台启动 WDA（进程 {pid}，不持有 XCTest 会话）",
                        "Launched WDA in the background (pid {pid}, no XCTest session)"
                    )),
                }
                // this device's record only: the other devices' background WDAs keep running and are attached to
                // again when switched back to
                if let Some(udid) = g.ios.device.as_ref().map(|d| d.udid.clone()) {
                    self.record_adopt(g, &udid, detached.pid(), *proof);
                }
                g.ios.dev.ddi_failures = 0;
                runner.diagnostics().detached_process(detached.pid());
                self.install_wda(g, runner, *client);
                // 状态在下面 online() 的健康检查里变成 Ready
            }
            StartOutcome::NeedsUnlock => {
                // 不退避的话，紧接着的 online() 会立刻重新启动，状态被改回「正在启动」，用户看不到要解锁
                g.ios
                    .wda_supervisor
                    .prompt(tokio::time::Instant::now(), "Unlock the phone; WDA will retry automatically");
                self.set_state(g, DeviceState::NeedsUnlock);
            }
            StartOutcome::Ddi { error: e, mount_failed } => {
                // 只有挂载失败才可能是缓存坏了；PHONE_USE_DDI_DIR 是用户自己的文件，从不删
                self.ddi_failed(g, mount_failed);
                let reason = phone_use_l10n::trf!("开发者镜像：{e}", "Developer disk image: {e}");
                if g.ios.wda_supervisor.prerequisite_failed(tokio::time::Instant::now(), reason.clone()) {
                    self.set_state(g, DeviceState::WdaStarting { last_error: Some(reason) });
                    if let Some(due) = g.ios.wda_supervisor.due() {
                        let wake = self.wake.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep_until(due).await;
                            wake.notify_one();
                        });
                    }
                }
            }
            StartOutcome::Wda(WdaError::NeedsAutomationPin) => {
                g.ios.wda_supervisor.prompt(
                    tokio::time::Instant::now(),
                    "Enter the Enable UI Automation passcode; WDA will retry automatically",
                );
                self.set_state(g, DeviceState::NeedsAutomationPin);
                self.notify(g, Event::NeedsAutomationPin);
            }
            failed @ (StartOutcome::Wda(_) | StartOutcome::Refused(_)) => {
                // 后台启动被拒绝和 XCTest 会话启动被拒绝（unexpected response）走同一条路：记失败，查证书
                let (e, refused_in_background) = match failed {
                    StartOutcome::Refused(m) => (WdaError::StartFailed(m.into()), true),
                    StartOutcome::Wda(e) => (e, false),
                    _ => unreachable!("上面只匹配了这两种"),
                };

                // 接上的后台 WDA 没应答：忘掉它，下一次重新后台启动（会先结束它）
                self.forget_detached_here(g);
                // StartFailed 自己就以「WDA 启动失败：」开头，日志和状态里再加一遍就重复了
                let e = match e {
                    WdaError::StartFailed(m) | WdaError::NotReadyInTime(m) => m.to_string(),
                    e => e.to_string(),
                };
                self.log.log(&phone_use_l10n::log_trf!("WDA 启动失败：{e}", "WDA failed to start: {e}"));
                self.wda_lost(g, &e);
                let refused = refused_in_background || phone_use_ios_wda::runner::launch_refused(&e);
                self.set_state(g, DeviceState::WdaStarting { last_error: Some(e) });
                if refused && g.ios.wda_supervisor.phase() != Phase::Failed {
                    g.ios.wda_supervisor.needs_human("Trust the developer or re-sign WDA, then Retry");
                    self.maybe_heal_certificate(g);
                }
            }
        }
        if g.ios.wda_supervisor.phase() == Phase::Failed {
            self.set_state(
                g,
                DeviceState::WdaFailed {
                    last_error: g.ios.wda_supervisor.reason().unwrap_or("WDA restart limit reached").into(),
                },
            );
        }
        self.publish(g);
    }
}

/// What proves a background WDA is the process recorded: its executable and when it started, as the phone lists them
/// (a pid alone may be another process's once the phone restarted, see [`crate::adopt::Record::proves`])
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Proof {
    pub executable: Option<String>,
    pub started: Option<String>,
}

/// `pid`'s proof as the phone gives it now
async fn proof_of(t: &mut Tunnel, procs: &[(u64, String)], pid: u64) -> Proof {
    let started = t.process_starts().await.ok().and_then(|s| s.get(&pid).cloned());
    Proof { executable: detached::executable_of(procs, pid), started }
}

/// 在挂镜像的隧道上准备 WDA：`known`（这台设备上的接管记录）那个进程还是它（进程号、可执行文件和启动时间都对上）就直接接上；
/// 否则在后台启动一个（会先结束已在运行的 WDA，包括旧版本用 XCTest 会话启动的）。连同这个进程的创建身份一起返回，记进接管记录
/// 作证明（[`crate::adopt`]）
async fn prepare_detached(
    t: &mut Tunnel,
    known: Option<crate::adopt::Record>,
    bundle: &str,
) -> Result<(Detached, Proof), DeviceError> {
    let procs = t.processes().await?;
    if let Some(r) = known
        && detached::is_wda(&procs, r.pid)
    {
        let proof = proof_of(t, &procs, r.pid).await;
        if r.proves(r.pid, proof.executable.as_deref(), proof.started.as_deref()) {
            return Ok((Detached::Adopted(r.pid), proof));
        }
    }
    let pid = t.launch_in_background(bundle, &phone_use_ios_wda::runner::launch_env()).await?;
    let procs = t.processes().await.unwrap_or_default();
    Ok((Detached::Launched(pid), proof_of(t, &procs, pid).await))
}

/// 打开手机系统日志流；打不开只记一笔（后台启动照样进行，只是认不出密码框）
async fn open_log(device: &Device) -> Option<LogStream> {
    match device.log_stream().await {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!(
                "{}",
                phone_use_l10n::log_trf!(
                    "打不开手机系统日志，认不出「Enable UI Automation」密码框：{e}",
                    "Couldn't open the phone's log, so the “Enable UI Automation” passcode prompt can't be detected: {e}"
                )
            );
            None
        }
    }
}

#[cfg(test)]
mod supervisor_tests {
    use super::*;
    use crate::protocol::{Request, Response};
    use std::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn ten_ddi_failures_retry_without_crash_budget_and_keep_cache_invalidation() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (d, dir) = crate::core::tests::test_daemon("ddi-retry");
                let mut g = d.inner.lock().await;
                let device = Device::from_usb(&phone_use_ios_device::UsbDevice::usb("TEST", 1));
                g.ios.device = Some(device.clone());
                let cache = d.cfg.ddi_cache_for(false);
                std::fs::create_dir_all(&cache).unwrap();
                let cached_file = cache.join("Image.dmg");
                std::fs::write(&cached_file, b"broken image").unwrap();
                let grant = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
                let epoch = g.ios.dev.core.text_epoch();
                for (index, seconds) in [5, 10, 20, 40, 60, 60, 60, 60, 60, 60].into_iter().enumerate() {
                    assert!(g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()));
                    g.ios.starting = Some(tokio::task::spawn_local(async {
                        StartOutcome::Ddi { error: "device socket io failed".into(), mount_failed: true }
                    }));
                    tokio::task::yield_now().await;
                    d.poll_start(&mut g).await;
                    assert_eq!(g.ios.wda_supervisor.attempts(), 0);
                    assert_eq!(g.ios.wda_supervisor.phase(), Phase::NeedsHuman);
                    assert!(matches!(g.state, DeviceState::WdaStarting { last_error: Some(_) }));
                    assert!(grant.check().is_ok(), "preparation must not revoke control grants");
                    assert_eq!(g.ios.dev.core.text_epoch(), epoch);
                    assert_eq!(g.ios.dev.ddi_failures, (index as u32 + 1) % 3);
                    assert_eq!(cached_file.exists(), index < 2, "cache is cleared on the third mount failure");
                    let status = d.wda_supervisor_status(&g);
                    assert_eq!(status["retryInMs"], seconds * 1000);
                    let reason = status["reason"].as_str().unwrap();
                    assert!(reason.contains("开发者镜像") || reason.contains("Developer disk image"));
                    tokio::time::advance(Duration::from_secs(seconds)).await;
                }
                assert!(g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()));
                g.ios.starting = Some(tokio::task::spawn_local(async move {
                    StartOutcome::Ready {
                        runner: WdaRunner::fake_alive(),
                        client: Box::new(WdaClient::new(DeviceTransport::new(device.provider(), 8100))),
                        mounted: None,
                        detached: Detached::Launched(42),
                        proof: Box::default(),
                    }
                }));
                tokio::task::yield_now().await;
                d.poll_start(&mut g).await;
                assert!(g.ios.runner.as_ref().unwrap().alive());
                assert!(g.ios.wda.is_some());
                assert_eq!(g.ios.dev.ddi_failures, 0);
                // online() publishes Ready only after the separate status/XCTest health checks.
                g.ios.wda_supervisor.ready(tokio::time::Instant::now());
                assert_eq!(g.ios.wda_supervisor.phase(), Phase::Ready);
                assert_eq!(g.ios.wda_supervisor.attempts(), 0);
                assert!(g.ios.wda_supervisor.due().is_none());
                std::fs::remove_dir_all(dir).unwrap();
            })
            .await;
    }

    #[tokio::test]
    async fn late_ddi_failure_preserves_an_existing_ready_runner() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (d, dir) = crate::core::tests::test_daemon("ddi-late");
                let mut g = d.inner.lock().await;
                let device = Device::from_usb(&phone_use_ios_device::UsbDevice::usb("TEST", 1));
                g.ios.runner = Some(WdaRunner::fake_alive());
                g.ios.wda = Some(WdaClient::new(DeviceTransport::new(device.provider(), 8100)));
                g.ios.wda_supervisor.ready(tokio::time::Instant::now());
                g.state = DeviceState::Ready;
                let revision = g.ios.wda_supervisor.revision();
                let runner_id = g.ios.runner.as_ref().unwrap().diagnostics().snapshot().identity.runner_id;
                let grant = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
                g.ios.starting = Some(tokio::task::spawn_local(async {
                    StartOutcome::Ddi { error: "late query failure".into(), mount_failed: false }
                }));
                tokio::task::yield_now().await;
                d.poll_start(&mut g).await;
                assert_eq!(g.state, DeviceState::Ready);
                assert_eq!(g.ios.wda_supervisor.phase(), Phase::Ready);
                assert_eq!(g.ios.wda_supervisor.revision(), revision);
                assert_eq!(g.ios.runner.as_ref().unwrap().diagnostics().snapshot().identity.runner_id, runner_id);
                assert!(g.ios.runner.as_ref().unwrap().alive());
                assert!(g.ios.wda.is_some());
                assert!(grant.check().is_ok());
                std::fs::remove_dir_all(dir).unwrap();
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn failures_are_bounded_and_only_human_retry_resets_the_host() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (d, dir) = crate::core::tests::test_daemon("wda-supervisor");
                let mut g = d.inner.lock().await;
                g.ios.device =
                    Some(Device::from_usb(&phone_use_ios_device::UsbDevice::usb("TEST", 1)));
                let start = tokio::time::Instant::now();
                assert!(g.ios.wda_supervisor.begin_launch(start));
                g.ios.wda_supervisor.ready(tokio::time::Instant::now());
                let epoch = g.ios.dev.core.text_epoch();
                let old_grant = d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).unwrap();
                d.wda_lost(&mut g, "runner exited");
                assert!(old_grant.current());
                assert!(old_grant.check().is_err());
                assert!(g.ios.dev.core.text_epoch() > epoch);
                d.publish(&g);
                drop(g);
                let status = d.handle(Request::Daemon, Instant::now(), Default::default()).await;
                let Response::Text { text, .. } = status else {
                    panic!("status unavailable");
                };
                let status: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(status["health"]["device"], "unavailable");
                let mut g = d.inner.lock().await;
                for seconds in [1, 2, 4] {
                    tokio::time::advance(Duration::from_secs(seconds)).await;
                    assert!(g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()));
                    g.ios.starting = Some(tokio::task::spawn_local(async {
                        StartOutcome::Wda(WdaError::StartFailed("synthetic launch failure".into()))
                    }));
                    tokio::task::yield_now().await;
                    d.poll_start(&mut g).await;
                }
                assert_eq!(g.ios.wda_supervisor.phase(), Phase::Failed);
                assert!(matches!(g.state, DeviceState::WdaFailed { .. }));
                assert!(!g.ios.wda_supervisor.begin_launch(start + Duration::from_secs(3600)));
                let generation = d.tasks.fence.snapshot().generation;
                drop(g);
                let req = Request::TaskControl {
                    id: "current".into(),
                    action: "retry_wda".into(),
                    step: Some(generation),
                    approve: true,
                    by: None,
                    for_pid: None,
                };
                let denied = d
                    .handle(
                        req.clone(),
                        Instant::now(),
                        crate::core::CallCtx { task: Some("agent-token".into()), ..Default::default() },
                    )
                    .await;
                assert!(matches!(denied, Response::Error { .. }));
                let accepted = d.handle(req, Instant::now(), Default::default()).await;
                assert!(matches!(accepted, Response::Text { .. }), "{accepted:?}");
                assert_eq!(d.inner.lock().await.ios.wda_supervisor.phase(), Phase::Missing);
                assert!(
                    d.tasks.fence.lease(phone_use_execution::control::Owner::Actor).is_err(),
                    "Retry must not clear the observation fence"
                );
                std::fs::remove_dir_all(dir).unwrap();
            })
            .await;
    }
}

#[cfg(test)]
mod p0a_prompt_tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn p0a_unlock_and_automation_pin_keep_periodic_launch_without_crash_budget() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for pin in [false, true] {
                    let (d, dir) = crate::core::tests::test_daemon("prompt-retry");
                    let mut g = d.inner.lock().await;
                    for _ in 0..5 {
                        assert!(g.ios.wda_supervisor.begin_launch(tokio::time::Instant::now()));
                        g.ios.starting = Some(tokio::task::spawn_local(async move {
                            if pin {
                                StartOutcome::Wda(WdaError::NeedsAutomationPin)
                            } else {
                                StartOutcome::NeedsUnlock
                            }
                        }));
                        tokio::task::yield_now().await;
                        d.poll_start(&mut g).await;
                        assert_eq!(g.ios.wda_supervisor.phase(), Phase::NeedsHuman);
                        assert_eq!(g.ios.wda_supervisor.attempts(), 0);
                        assert!(g.ios.wda_supervisor.due().is_some(), "prompt state must schedule another launch");
                        assert_eq!(
                            g.ios.wda_supervisor.due().unwrap().saturating_duration_since(tokio::time::Instant::now()),
                            Duration::from_secs(5)
                        );
                        tokio::time::advance(Duration::from_secs(5)).await;
                    }
                    std::fs::remove_dir_all(dir).unwrap();
                }
            })
            .await;
    }
}

#[cfg(test)]
mod p0a_policy_tests {
    use super::*;
    use phone_use_execution::{
        control::{ControlPhase, Owner},
        wda_supervisor::Supervisor,
    };
    #[tokio::test]
    async fn p0a_transient_health_miss_keeps_grants_and_restart_budget() {
        let (d, dir) = crate::core::tests::test_daemon("health-miss-fence");
        let mut g = d.inner.lock().await;
        g.ios.wda_supervisor.ready(tokio::time::Instant::now());
        let lease = d.tasks.fence.lease(Owner::Actor).unwrap();
        let revision = g.ios.wda_supervisor.revision();
        d.health_loss(&mut g, false);
        assert_eq!(g.ios.wda_supervisor.revision(), revision);
        assert!(lease.check().is_ok());
        d.health_loss(&mut g, true);
        assert!(lease.check().is_err());
        assert_eq!(d.tasks.fence.snapshot().phase, ControlPhase::Reobserving);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[tokio::test]
    async fn p0a_planned_install_restarts_from_failed_or_human_without_charging_budget() {
        let (d, dir) = crate::core::tests::test_daemon("planned-install");
        let mut g = d.inner.lock().await;
        for failed in [false, true] {
            g.ios.wda_supervisor = Supervisor::default();
            let now = tokio::time::Instant::now();
            g.ios.wda_supervisor.ready(now);
            if failed {
                for seconds in [1, 2, 4] {
                    g.ios.wda_supervisor.lost(now, "crash");
                    g.ios.wda_supervisor.begin_launch(now + Duration::from_secs(seconds));
                    g.ios.wda_supervisor.ready(now);
                }
                g.ios.wda_supervisor.lost(now, "crash");
                assert_eq!(g.ios.wda_supervisor.phase(), Phase::Failed);
            } else {
                g.ios.wda_supervisor.needs_human("certificate");
            }
            d.wda_replaced(&mut g);
            assert_eq!(g.ios.wda_supervisor.phase(), Phase::Missing);
            assert_eq!(g.ios.wda_supervisor.attempts(), 0);
            assert!(g.ios.wda_supervisor.begin_launch(now));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Prefer a recorded installed bundle, otherwise require one unambiguous WDA runner.
fn installed_wda_bundle(apps: &[phone_use_ios_device::AppInfo], recorded: Option<&str>) -> Option<String> {
    if let Some(bundle) = recorded.filter(|b| apps.iter().any(|a| a.bundle_id == *b)) {
        return Some(bundle.into());
    }
    let mut runners = apps.iter().filter(|a| a.executable == "WebDriverAgentRunner-Runner");
    let runner = runners.next()?;
    runners.next().is_none().then(|| runner.bundle_id.clone())
}

#[cfg(test)]
mod signing_free_tests {
    use super::*;

    #[test]
    fn installed_wda_needs_no_account_or_signing_record() {
        let app = |bundle: &str, executable: &str| phone_use_ios_device::AppInfo {
            name: "runner".into(),
            bundle_id: bundle.into(),
            executable: executable.into(),
            path: String::new(),
            schemes: vec![],
        };
        let apps = vec![app("com.example.WDA", "WebDriverAgentRunner-Runner"), app("other", "Other")];
        assert_eq!(installed_wda_bundle(&apps, None).as_deref(), Some("com.example.WDA"));
        assert_eq!(installed_wda_bundle(&apps, Some("missing")).as_deref(), Some("com.example.WDA"));
        let mut ambiguous = apps;
        ambiguous.push(app("second.WDA", "WebDriverAgentRunner-Runner"));
        assert_eq!(installed_wda_bundle(&ambiguous, None), None);
        assert_eq!(installed_wda_bundle(&ambiguous, Some("second.WDA")).as_deref(), Some("second.WDA"));
        assert_eq!(installed_wda_bundle(&[], None), None);
    }
}
