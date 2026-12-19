// Real SessionDevice, gateway queue/controller and TaskLoop, with an in-memory relay and planner.
use super::*;
use crate::{
    gateway::{Config, Gateway},
    relay::{self, Frame},
};
use std::collections::{HashMap, HashSet};

const SERIAL: &str = "00008020-000925043499002E";
const FOCUS_EN: &str = "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up";
const FOCUS_ZH: &str = "屏幕上没有键盘(没有输入框获得焦点),什么都没输;先点一下输入框,截图确认键盘出来了再输入";
fn unavailable() -> Value {
    json!({"kind":"error","message":"WDA unavailable (starting)"})
}
fn unknown() -> Value {
    json!({"kind":"error","message":"WDA request timed out (it was sent)","failure":{"delivery":"unknown","stage":"reply"}})
}
fn ok() -> Value {
    json!({"kind":"text","text":"ok"})
}
fn tap() -> Value {
    act("phone_tap", json!({"x":20,"y":50}), "Focus the draft field")
}
fn typing() -> Value {
    act("phone_type_text", json!({"text":"draft", "submit":false}), "Type a draft")
}
fn done() -> Value {
    json!({"type":"done","message":"verified"})
}
#[derive(Default)]
struct Script {
    observations: VecDeque<Value>,
    actions: VecDeque<Value>,
    inputs: Vec<String>,
    observation_grants: Vec<bool>,
    foreign_after_action: bool,
    hold_recovery: bool,
    guard_refs: Vec<(String, String)>,
    foreground_reads: VecDeque<String>,
}
struct LiveFixture {
    gateway: Arc<Gateway>,
    session: Arc<Session>,
    lease: Option<crate::control::TaskLease>,
    planner: FakePlanner,
    script: Arc<StdMutex<Script>>,
    cancel: CancellationToken,
    _dir: tempfile::TempDir,
}
impl LiveFixture {
    async fn new(replies: Vec<Value>, script: Script) -> Self {
        Self::new_on(Platform::Ios, replies, script).await
    }
    async fn new_on(platform: Platform, replies: Vec<Value>, script: Script) -> Self {
        let serial = match platform {
            Platform::Ios => SERIAL,
            Platform::Android => "android:AI_TEST",
            Platform::Harmony => "harmony:AI_TEST",
        };
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::new(
            Config {
            tokens_file: None,
            cookie_secure: false,
            port: 8787,
                token: "test".into(),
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
        let (session, _, mut frames) = gateway.create_test_session(platform, serial).await;
        let lease = session.claim_task().await.unwrap();
        let cancel = session.cancel.child_token();
        session
            .tasks
            .install(
                &session.id,
                TaskState::new("task".into(), "Play the game", None, vec![], true),
                cancel.clone(),
                Some(lease.clone()),
                &[],
            )
            .await
            .unwrap();
        let script = Arc::new(StdMutex::new(script));
        let state = script.clone();
        let controller = session.controller.get().unwrap().clone();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if frame.kind != relay::REQUEST {
                    continue;
                }
                let envelope: Value = serde_json::from_slice(&frame.payload).unwrap();
                let op = envelope["request"]["op"].as_str().unwrap();
                let mut result = {
                    let mut state = state.lock().unwrap();
                    if op == "observe" {
                        state.observation_grants.push(envelope["control"]["inputBlocked"] == true);
                        state.observations.pop_front().unwrap_or_else(|| json!({"kind":"text","text":json!({
                            "deviceId":if state.foreign_after_action && !state.inputs.is_empty() { "another-device" } else { serial },
                            "imageBase64":crate::gateway::boundary_tests::test_jpeg(), "caption":"fresh 390x844 points", "elementsText":""
                        }).to_string()}))
                    } else if op == "status" {
                        json!({"kind":"text","text":json!({"taps":state.inputs.iter().filter(|op| *op == "tap").count()}).to_string()})
                    } else if op == "screenshot" {
                        json!({"kind":"image","jpeg_base64":crate::gateway::boundary_tests::test_jpeg(),"caption":"fresh 390x844 points"})
                    } else {
                        state.inputs.push(op.into());
                        state.actions.pop_front().unwrap_or_else(ok)
                    }
                };
                if let Some(id) = envelope["control"]["frameGuard"].as_str() {
                    state.lock().unwrap().guard_refs.push((op.to_owned(), id.to_owned()));
                    if matches!(op,"observe"|"screenshot") {result["frameGuard"] = json!(id);}
                }
                if envelope["control"]["probeForeground"] == true {
                    assert_eq!(op, "observe");
                    assert_eq!(envelope["control"]["inputBlocked"], true);
                    if envelope["control"]["calculatorPanel"] == true {
                        assert!(envelope["request"]["limit"].as_u64().unwrap() > 0);
                    } else {
                        assert_eq!(envelope["request"]["limit"], 0);
                    }
                    if let Some(app) = state.lock().unwrap().foreground_reads.pop_front() {
                        result["observedApp"] = app.into();
                    }
                }
                if state.lock().unwrap().hold_recovery && op == "tap" {
                    controller
                        .handle_event(&Frame::json(
                            relay::EVENT,
                            0,
                            &json!({"deviceId":serial,"event":{"type":"state","state":"wda_starting"}}),
                        ))
                        .unwrap();
                }
                controller
                    .handle_result(Frame::json(
                        relay::RESULT,
                        frame.request_id,
                        &json!({"deviceId":serial,"result":result}),
                    ))
                    .await
                    .unwrap();
            }
        });
        let planner =
            FakePlanner(Arc::new(FakePlannerState { replies: StdMutex::new(replies.into()), ..Default::default() }));
        Self { gateway, session, lease: Some(lease), planner, script, cancel, _dir: dir }
    }
    fn task(&self) -> TaskLoop<'_, SessionDevice, FakePlanner> {
        TaskLoop::new(
            &self.session.tasks,
            &self.session.id,
            "task",
            SessionDevice { session: self.session.clone(), lease: self.lease.as_ref().unwrap().clone() },
            self.planner.clone(),
            vec![],
            vec![],
            self.cancel.clone(),
        )
    }
    fn generation(&self) -> u64 {
        self.session.control_lease().map_or(0, |l| l.generation())
    }
    fn input_ops(&self) -> Vec<String> {
        self.script.lock().unwrap().inputs.clone()
    }
    async fn close(self) {
        self.gateway.close().await;
    }
}

#[tokio::test]
async fn unavailable_initial_and_post_navigation_observations_keep_the_task_lease() {
    for initial in [true, false] {
        let f = LiveFixture::new(if initial { vec![done()] } else { vec![tap(), done()] }, Script {
            observations: if initial { vec![unavailable()] } else { vec![json!({"kind":"text","text":json!({"deviceId":SERIAL,"imageBase64":crate::gateway::boundary_tests::test_jpeg(),"caption":"initial 390x844 points","elementsText":""}).to_string()}), unavailable()] }.into(),
            ..Default::default()
        }).await;
        let generation = f.generation();
        assert_eq!(f.task().run().await.unwrap(), "verified");
        assert_eq!(f.generation(), generation);
        assert_eq!(f.session.tasks.snapshot().await["recovery"]["attempt"], 1);
        assert_eq!(f.input_ops(), if initial { vec![] } else { vec!["tap"] });
        assert!(f.script.lock().unwrap().observation_grants.iter().all(|read_only| *read_only));
        f.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn uncertain_action_reconciles_with_fresh_observation_without_replaying() {
    let initial = json!({"kind":"text","text":json!({"deviceId":SERIAL,"imageBase64":crate::gateway::boundary_tests::test_jpeg(),"caption":"initial 390x844 points","elementsText":""}).to_string()});
    let f = LiveFixture::new(
        vec![tap(), done()],
        Script {
            observations: vec![initial, unavailable()].into(),
            actions: vec![unknown()].into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(f.task().run().await.unwrap(), "verified");
    assert_eq!(f.input_ops(), ["tap"]);
    assert_eq!(f.session.tasks.snapshot().await["steps"][0]["state"], "uncertain");
    assert!(f.session.mcp_activity.action_blocked().await.is_none());
    let next = f
        .session
        .run_task_command(
            json!({"deviceId":SERIAL,"requestId":"later","tool":"phone_tap","args":{"x":2,"y":3}}),
            StepDispatch::new(&f.cancel),
            f.lease.as_ref().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(next["kind"], "text");
    assert_eq!(f.input_ops(), ["tap", "tap"]);
    f.close().await;
}

#[tokio::test]
async fn typing_focus_replans_only_after_fresh_observation_and_tap_in_both_languages() {
    for message in [FOCUS_EN, FOCUS_ZH] {
        let f = LiveFixture::new(
            vec![typing(), tap(), typing(), done()],
            Script {
                actions: vec![json!({"kind":"error","message":message}), ok(), ok()].into(),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(f.task().run().await.unwrap(), "verified");
        assert_eq!(f.input_ops(), ["type_text", "tap", "type_text"]);
        let snapshot = f.session.tasks.snapshot().await;
        assert_eq!(
            snapshot["steps"].as_array().unwrap().iter().map(|s| s["state"].as_str().unwrap()).collect::<Vec<_>>(),
            ["failed", "succeeded", "succeeded"]
        );
        assert!(f.script.lock().unwrap().observation_grants.len() >= 4);
        f.close().await;
    }
}

#[tokio::test]
async fn blind_typing_and_unresolved_completion_keep_existing_replan_limits() {
    for after_focus in [false, true] {
        let f = LiveFixture::new(
            if after_focus { vec![typing(), tap(), done()] } else { vec![typing(), done()] },
            Script { actions: vec![json!({"kind":"error","message":FOCUS_EN})].into(), ..Default::default() },
        )
        .await;
        assert!(f.task().run().await.is_err());
        assert_eq!(f.input_ops().iter().filter(|op| *op == "type_text").count(), 1);
        f.close().await;
    }
    let f = LiveFixture::new(
        vec![typing(); 5],
        Script { actions: vec![json!({"kind":"error","message":FOCUS_EN})].into(), ..Default::default() },
    )
    .await;
    assert!(f.task().run().await.unwrap_err().message.to_lowercase().contains("focus"));
    assert_eq!(f.input_ops(), ["type_text"]);
    assert_eq!(f.planner.0.full_turns.lock().unwrap().len(), 4);
    assert_eq!(f.session.tasks.snapshot().await["steps"].as_array().unwrap().len(), 1);
    f.close().await;
}

#[tokio::test]
async fn a_second_failed_focus_attempt_stops_and_explicit_unknown_is_never_downgraded() {
    let f = LiveFixture::new(
        vec![typing(), tap(), typing()],
        Script {
            actions: vec![json!({"kind":"error","message":FOCUS_EN}), ok(), json!({"kind":"error","message":FOCUS_EN})]
                .into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(f.task().run().await.unwrap_err().message, FOCUS_EN);
    assert_eq!(f.input_ops(), ["type_text", "tap", "type_text"]);
    f.close().await;
    let f = LiveFixture::new(
        vec![typing(), tap()],
        Script {
            actions: vec![json!({"kind":"error","message":FOCUS_EN,"failure":{"delivery":"unknown","stage":"reply"}})]
                .into(),
            ..Default::default()
        },
    )
    .await;
    assert!(f.task().run().await.is_err());
    assert_eq!(f.input_ops(), ["type_text"]);
    assert!(f.session.mcp_activity.action_blocked().await.is_some());
    f.close().await;
}

#[tokio::test]
async fn recovery_retains_task_ownership_and_stop_releases_it_without_erasing_unknown() {
    let mut f = LiveFixture::new(
        vec![tap(), done()],
        Script { actions: vec![unknown()].into(), hold_recovery: true, ..Default::default() },
    )
    .await;
    let lease = f.lease.take().unwrap();
    let (session, planner, cancel) = (f.session.clone(), f.planner.clone(), f.cancel.clone());
    let running = tokio::spawn(async move {
        let task = TaskLoop::new(
            &session.tasks,
            &session.id,
            "task",
            SessionDevice { session: session.clone(), lease },
            planner,
            vec![],
            vec![],
            cancel.clone(),
        );
        tokio::select! { biased; _=cancel.cancelled()=>{}, _=Box::pin(task.run())=>{} }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.session.tasks.snapshot().await["state"] != "recovering" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let command = |id: &str| json!({"deviceId":SERIAL,"requestId":id,"tool":"phone_tap","args":{"x":3,"y":4}});
    assert_eq!(f.session.run_command(command("during"), CancellationToken::new()).await.unwrap_err().status, 409);
    let status = tokio::time::timeout(
        Duration::from_secs(1),
        f.session.run_command(
            json!({"deviceId":SERIAL,"requestId":"recovery-status","tool":"phone_status"}),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("read-only status must not wait for WDA readiness")
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(status["text"].as_str().unwrap()).unwrap()["taps"], 1);
    assert_eq!(f.input_ops(), ["tap"]);
    f.session.tasks.stop("task").await.unwrap();
    running.await.unwrap();
    // Admission is now released, but Unknown is still a write barrier, not a stale-task error.
    let blocked = f.session.run_command(command("stopped-unknown"), CancellationToken::new()).await.unwrap_err();
    assert_eq!(blocked.status, 409);
    assert!(blocked.message.contains("observ"));
    assert_eq!(f.input_ops(), ["tap"]);
    f.session
        .run_command(
            json!({"deviceId":SERIAL,"requestId":"check-screen","tool":"phone_screenshot"}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(f.session.run_command(command("checked"), CancellationToken::new()).await.unwrap()["kind"], "error");
    assert_eq!(f.input_ops(), ["tap", "tap"]);
    f.close().await;
}

#[tokio::test]
async fn two_recovery_episodes_replan_three_distinct_uncertain_steps() {
    let replies = (1..=3).map(|x| act("phone_tap", json!({"x":x,"y":7}), "Inspect a different target")).collect();
    let f = LiveFixture::new(replies, Script { actions: vec![unknown(); 3].into(), ..Default::default() }).await;
    assert!(f.task().run().await.unwrap_err().message.contains("恢复次数上限"));
    let state = f.session.tasks.snapshot().await;
    let steps = state["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().all(|step| step["state"] == "uncertain"));
    assert_eq!(steps.iter().map(|step| step["args"]["x"].as_i64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(f.planner.0.full_turns.lock().unwrap().len(), 3);
    assert_eq!(f.input_ops(), ["tap", "tap", "tap"]);
    assert!(f.session.mcp_activity.action_blocked().await.is_some());
    f.close().await;
}

#[tokio::test]
async fn android_unicode_submit_waits_for_confirmation_then_sends_once() {
    let action = act("phone_type_text", json!({"text":"你好，安卓 👋","submit":true}), "输入用户指定的中文并提交");
    let f = LiveFixture::new_on(Platform::Android, vec![action, done()], Script::default()).await;
    f.session.tasks.update("task", |t| t.state.auto_confirm = false).await.unwrap();
    let approve = async {
        loop {
            let state = f.session.tasks.snapshot().await;
            if state["state"] == "awaiting_confirmation" {
                assert!(f.input_ops().is_empty(), "no typing or submit before approval");
                assert_mcp_takeover_rejected(&f).await;
                f.session
                    .tasks
                    .confirm("task", state["confirmation"]["actionId"].as_str().unwrap(), true)
                    .await
                    .unwrap();
                return;
            }
            tokio::task::yield_now().await;
        }
    };
    let run = async { f.task().run().await };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, approve) }).await.unwrap();
    assert_eq!(result.unwrap(), "verified");
    assert_eq!(f.input_ops(), ["type_text"]);
    assert_eq!(f.planner.0.full_turns.lock().unwrap().len(), 2);
    assert_eq!(f.script.lock().unwrap().observation_grants.len(), 2);
    f.close().await;
}

#[tokio::test]
async fn recovery_disconnect_foreign_identity_and_uncertain_text_preserve_their_causes() {
    for foreign in [false, true] {
        let f = LiveFixture::new(
            vec![tap(), done()],
            Script { actions: vec![unknown()].into(), foreign_after_action: foreign, ..Default::default() },
        )
        .await;
        if foreign {
            assert!(f.task().run().await.unwrap_err().message.contains("identity"));
            assert!(f.session.mcp_activity.action_blocked().await.is_some());
        } else {
            let mut task = f.task();
            f.session.cancel.cancel();
            assert!(task.recover().await.is_err());
        }
        f.close().await;
    }
    for text in [false, true] {
        let action = if text {
            typing()
        } else {
            let mut action = tap();
            action["requiresConfirmation"] = json!(true);
            action
        };
        let f = LiveFixture::new(vec![action], Script { actions: vec![unknown()].into(), ..Default::default() }).await;
        let error = if text {
            f.task().run().await.unwrap_err()
        } else {
            f.session.tasks.update("task", |t| t.state.auto_confirm = false).await.unwrap();
            let approve = async {
                loop {
                    let state = f.session.tasks.snapshot().await;
                    if state["state"] == "awaiting_confirmation" {
                        f.session
                            .tasks
                            .confirm("task", state["confirmation"]["actionId"].as_str().unwrap(), true)
                            .await
                            .unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            };
            let (result, ()) = tokio::join!(Box::pin(f.task().run()), approve);
            result.unwrap_err()
        };
        assert!(error.message.contains("结果不确定"), "{error}");
        assert_eq!(f.input_ops().len(), 1);
        f.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_deadline_and_episode_limit_are_not_reported_as_stale_leases() {
    let f = LiveFixture::new(vec![], Script { ..Default::default() }).await;
    f.session
        .controller
        .get()
        .unwrap()
        .handle_event(&Frame::json(
            relay::EVENT,
            0,
            &json!({"deviceId":SERIAL,"event":{"type":"state","state":"wda_starting"}}),
        ))
        .unwrap();
    let mut task = f.task();
    let error = task.recover().await.err().unwrap();
    assert!(error.message.contains("120"), "{error}");
    assert_eq!(f.session.tasks.snapshot().await["recovery"]["attempt"], 1);
    drop(task);
    f.session
        .controller
        .get()
        .unwrap()
        .handle_event(&Frame::json(relay::EVENT, 0, &json!({"deviceId":SERIAL,"event":{"type":"ready"}})))
        .unwrap();
    let mut task = f.task();
    assert!(task.recover().await.is_ok());
    assert!(task.recover().await.is_ok());
    assert!(task.recover().await.err().unwrap().message.contains("次数上限"));
    drop(task);
    f.close().await;
}

#[tokio::test]
async fn unrelated_action_error_is_not_hidden_by_lease_or_recovery_errors() {
    let f = LiveFixture::new(
        vec![tap()],
        Script {
            actions: vec![json!({"kind":"error","message":"Fixture validation failure"})].into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(f.task().run().await.unwrap_err().message, "Fixture validation failure");
    assert_eq!(f.input_ops(), ["tap"]);
    assert_eq!(f.session.tasks.snapshot().await["steps"][0]["state"], "failed");
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn same_holder_waits_for_ready_then_observes_without_advancing_generation() {
    let f = LiveFixture::new(vec![], Script::default()).await;
    let controller = f.session.controller.get().unwrap();
    controller
        .handle_event(&Frame::json(
            relay::EVENT,
            0,
            &json!({"deviceId":SERIAL,"event":{"type":"state","state":"wda_starting"}}),
        ))
        .unwrap();
    let generation = f.generation();
    let ready = async {
        while f.session.tasks.snapshot().await["state"] != "recovering" {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            f.session
                .run_command(
                    json!({"deviceId":SERIAL,"requestId":"other","tool":"phone_tap","args":{"x":1,"y":2}}),
                    CancellationToken::new()
                )
                .await
                .unwrap_err()
                .status,
            409
        );
        controller
            .handle_event(&Frame::json(relay::EVENT, 0, &json!({"deviceId":SERIAL,"event":{"type":"ready"}})))
            .unwrap();
    };
    let mut task = f.task();
    let (result, ()) = tokio::join!(Box::pin(task.recover()), ready);
    assert!(result.is_ok());
    assert_eq!(f.generation(), generation);
    assert_eq!(f.script.lock().unwrap().observation_grants, [true]);
    assert!(f.input_ops().is_empty());
    drop(task);
    f.close().await;
}

#[tokio::test]
async fn supervisor_health_drives_existing_task_recovery_without_a_restart_request() {
    use phone_use_execution::wda_supervisor::Supervisor;
    let f = LiveFixture::new(vec![done()], Script::default()).await;
    let controller = f.session.controller.get().unwrap().clone();
    let mut supervisor = Supervisor::default();
    supervisor.begin_launch(tokio::time::Instant::now()); supervisor.ready(tokio::time::Instant::now());
    let publish = |supervisor: &Supervisor| controller.handle_event(&Frame::json(relay::EVENT, 0,
        &json!({"deviceId":SERIAL,"event":{"type":"health_updated","snapshot":supervisor.health(9)}}))).unwrap();
    publish(&supervisor);
    let generation = f.session.control.fence().snapshot().generation;
    supervisor.lost(tokio::time::Instant::now(), "runner exited");
    publish(&supervisor);
    let mut task = f.task();
    let refused = task.device.execute(tap(), StepDispatch::new(&f.cancel)).await.unwrap();
    assert_eq!(refused["failure"]["delivery"], "not_sent");
    assert!(recoverable_wda_error(refused["message"].as_str().unwrap()));
    assert!(f.script.lock().unwrap().inputs.is_empty());
    {
    let recovery = task.recover();
    tokio::pin!(recovery);
    assert!(tokio::time::timeout(Duration::from_millis(10), &mut recovery).await.is_err());
    assert!(supervisor.begin_launch(tokio::time::Instant::now() + Duration::from_secs(1)));
    supervisor.ready(tokio::time::Instant::now()); publish(&supervisor);
    assert!(recovery.await.is_ok());
    }
    drop(task);
    assert_eq!(f.session.control.fence().snapshot().generation, generation);
    assert!(f.script.lock().unwrap().inputs.is_empty(), "readiness and observation cannot replay tap or restart WDA");
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn p0a_not_sent_typing_recovers_and_replans_as_failed() {
    let f = LiveFixture::new(vec![tap(), typing(), done()], Script {
        actions: vec![ok(), json!({"kind":"error","message":"WDA unavailable (starting)","failure":{"delivery":"not_sent","stage":"preflight"}})].into(),
        ..Default::default()
    }).await;
    assert_eq!(f.task().run().await.unwrap(), "verified");
    assert_eq!(f.session.tasks.snapshot().await["steps"][1]["state"], "failed");
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn p0a_supervisor_terminal_human_states_fail_ready_immediately() {
    for phase in ["needs_human", "stopped", "failed"] {
        let f = LiveFixture::new(vec![], Script::default()).await;
        let mut health = phone_use_execution::wda_supervisor::Supervisor::default().health(0);
        health.revision = 100;
        health.capabilities.revision = 100;
        health.capabilities.entries.get_mut("wda").unwrap().constraints.insert("phase".into(), phase.into());
        f.session.controller.get().unwrap().handle_event(&Frame::json(relay::EVENT, 0, &json!({"deviceId":SERIAL,"event":{"type":"health_updated","snapshot":health}}))).unwrap();
        let device = SessionDevice { session:f.session.clone(), lease:f.lease.as_ref().unwrap().clone() };
        assert!(device.ready(f.cancel.clone()).await.is_err(), "{phase}");
        f.close().await;
    }
}

#[tokio::test]
async fn new_goal_invalidates_a_previously_planned_action() {
    let f = LiveFixture::new(vec![tap(), done()], Script::default()).await;
    let mut worker = f.task();
    let Next::Action { action, observation_id, timings, planned } = worker.next_action().await.unwrap() else {
        panic!("no action")
    };
    assert!(f.input_ops().is_empty());
    let update = f.session.tasks.steer("task", "Do not tap. Only read the current screen.").await.unwrap();
    assert_eq!(update["instruction"], "Do not tap. Only read the current screen.");
    worker.dispatch(action, &observation_id, timings, planned).await.unwrap();
    let actual = f.input_ops();
    drop(worker);
    f.close().await;
    assert!(actual.is_empty(), "old plan reached device after goal update: {actual:?}");
}
#[tokio::test]
async fn an_unknown_side_effect_cannot_trigger_a_focus_retry() {
    let mut error = phone_use_protocol::ExecutionError::new(
        phone_use_protocol::ErrorCode::DeliveryUnknown,
        phone_use_protocol::Delivery::NotSent,
        phone_use_protocol::FailureStage::Preflight,
        phone_use_protocol::TraceContext::default(),
    );
    error.side_effect_delivery = Some(phone_use_protocol::Delivery::Unknown);
    let reply = json!({"kind":"error", "message":FOCUS_EN, "error":error,
        "failure":{"delivery":"not_sent", "stage":"preflight"}});
    let f = LiveFixture::new(vec![typing(), tap()], Script { actions: vec![reply].into(), ..Default::default() }).await;
    assert!(f.task().run().await.is_err());
    assert_eq!(f.input_ops(), ["type_text"]);
    assert_eq!(f.session.tasks.snapshot().await["steps"][0]["state"], "uncertain");
    f.close().await;
}

#[tokio::test]
async fn undelivered_focus_tap_stops_the_plan_across_platforms() {
    for platform in [Platform::Android, Platform::Harmony, Platform::Ios] {
        let reply = json!({"kind":"text","text":"skipped","delivery":"not_sent"});
        let plan = json!({"type":"plan","actions":[tap(),typing()]});
        let f = LiveFixture::new_on(platform, vec![plan], Script { actions: vec![reply].into(), ..Default::default() }).await;
        let err = f.task().run().await.unwrap_err();
        assert_eq!(err.status,409,"{}",err.message);
        assert_eq!(f.input_ops(),["tap"]);
        f.session.tasks.finish("task", TaskPhase::Failed, None, Some(err.message)).await;
        let snapshot = f.session.tasks.snapshot().await;
        let history = f.session.tasks.store.as_ref().unwrap().0.history().await;
        assert_eq!(snapshot["steps"][0]["state"],"failed");
        assert_eq!(history["tasks"][0]["lastStep"],"failed");
        f.close().await;
    }
}

#[tokio::test]
async fn explicit_delivery_controls_task_and_history_on_all_platforms() {
    for platform in [Platform::Android, Platform::Harmony, Platform::Ios] {
        for (delivery, expected, uncertain) in [("unknown", "uncertain", json!(1)), ("not_sent", "failed", Value::Null)]
        {
            // The same non-WDA error text must not determine the delivery state.
            let reply = json!({"kind":"error", "message":"执行器未返回成功", "deliveryInferred":true,
                "failure":{"delivery":delivery, "stage":"reply"}});
            let f = LiveFixture::new_on(
                platform,
                vec![tap()],
                Script { actions: vec![reply].into(), ..Default::default() },
            )
            .await;
            let err = f.task().run().await.unwrap_err();
            assert_eq!(f.input_ops(), ["tap"]);
            if delivery == "unknown" {
                assert!(f.session.mcp_activity.action_blocked().await.is_some());
            }
            f.session.tasks.finish("task", TaskPhase::Failed, None, Some(err.message)).await;
            let snap = f.session.tasks.snapshot().await;
            let history = f.session.tasks.store.as_ref().unwrap().0.history().await;
            let row = &history["tasks"][0];
            assert_eq!(snap["steps"][0]["state"], expected);
            assert_eq!(row["lastStep"], expected);
            assert_eq!(row["lastUncertainStep"], uncertain);
            f.close().await;
        }
    }
}

#[tokio::test]
async fn steering_while_pending_cancels_the_old_step_before_dispatch() {
    let f = LiveFixture::new(vec![tap(), done(), done()], Script::default()).await;
    let history = &f.session.tasks.store.as_ref().unwrap().0;
    let steer = async {
        loop {
            if history.history().await["tasks"][0]["lastStep"] == "pending" {
                break;
            }
            tokio::task::yield_now().await;
        }
        let updated = f.session.tasks.steer("task", "Stop. No further device input.").await.unwrap();
        assert!(f.input_ops().is_empty());
        assert_eq!(updated["steps"][0]["state"], "pending");
    };
    let (_, outcome) =
        tokio::time::timeout(std::time::Duration::from_secs(4), async { tokio::join!(biased; steer, f.task().run()) })
            .await
            .unwrap();
    let inputs = f.input_ops();
    assert_eq!(outcome.unwrap(), "verified");
    assert_eq!(history.history().await["tasks"][0]["lastStep"], "cancelled");
    f.close().await;
    assert!(inputs.is_empty(), "old plan executed by full worker after accepted goal change");
}

#[tokio::test(start_paused = true)]
async fn confirmation_preview_expires_without_polling_or_authorizing_input() {
    let mut action = tap();
    action["args"] = json!({"x":0,"y":0});
    action["reason"] = json!("Send");
    let obs = json!({"deviceId":SERIAL,"imageBase64":crate::gateway::boundary_tests::test_jpeg(),
        "caption":"1x1 points","elementsText":"","coordinateMapping":{"offsetX":0,"offsetY":0,"scaleX":1,"scaleY":1}});
    let script = Script { observations: [json!({"kind":"text","text":obs.to_string()})].into(), ..Default::default() };
    let f = LiveFixture::new(vec![action], script).await;
    let mut task = f.task();
    task.guard_enabled = true;
    let tasks = &f.session.tasks;
    let review = async {
        let id = loop {
            if let Some(id) = tasks.snapshot().await["confirmation"]["actionId"].as_str() {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        assert!(tasks.confirmation_preview("task",&id).await.is_ok());
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        let state = tasks.snapshot().await;
        assert_eq!(state["state"],"awaiting_confirmation");
        assert!(state["confirmation"]["canPreview"].is_null());
        assert_eq!(tasks.confirmation_preview("task",&id).await.unwrap_err().status,409);
        tasks.confirm("task",&id,false).await.unwrap();
    };
    let (_,()) = tokio::time::timeout(Duration::from_secs(40),async{tokio::join!(task.run(),review)}).await.unwrap();
    assert!(f.input_ops().is_empty());
    f.close().await;
}

#[tokio::test]
async fn superseded_confirmation_cannot_authorize_the_previous_goal() {
    let submit = act("phone_type_text", json!({"text":"draft","submit":true}), "Submit draft");
    let f = LiveFixture::new_on(Platform::Android, vec![submit, done()], Script::default()).await;
    f.session.tasks.update("task", |t| t.state.auto_confirm = false).await.unwrap();
    let change = async {
        loop {
            let state = f.session.tasks.snapshot().await;
            if let Some(id) = state["confirmation"]["actionId"].as_str() {
                let updated = f.session.tasks.steer("task", "Stop. Do not submit").await.unwrap();
                assert!(updated["confirmation"].is_null());
                assert_eq!(f.session.tasks.confirm("task", id, true).await.unwrap_err().status, 409);
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(f.task().run(), change)
    }).await.unwrap();
    assert_eq!(outcome.unwrap(), "verified");
    assert!(f.input_ops().is_empty());
    assert_eq!(f.session.tasks.snapshot().await["steps"][0]["state"], "cancelled");
    f.close().await;
}

#[tokio::test]
async fn explicit_unknown_text_ack_is_not_success() {
    let reply = json!({"kind":"text","text":"ack","delivery":"unknown"});
    let f = LiveFixture::new_on(
        Platform::Android,
        vec![tap(), tap(), done()],
        Script { actions: vec![reply].into(), ..Default::default() },
    )
    .await;
    let result = f.task().run().await;
    let status = f.session.tasks.snapshot().await["steps"][0]["state"].clone();
    let actual = f.input_ops();
    assert!(f.session.mcp_activity.action_blocked().await.is_some());
    f.close().await;
    assert_eq!(status, "uncertain", "explicit unknown became {status}, inputs={actual:?}, outcome={result:?}");
    assert_eq!(actual, ["tap"]);
    assert!(result.is_err());
}
#[tokio::test]
async fn unknown_side_effect_blocks_following_action() {
    let reply = json!({"kind":"text","text":"element missing","outcome":{"tapped_nothing":true,"side_effect_delivery":"unknown"}});
    let f = LiveFixture::new_on(
        Platform::Android,
        vec![missed_element("A"), done()],
        Script { actions: vec![reply].into(), ..Default::default() },
    )
    .await;
    let result = f.task().run().await;
    assert!(result.is_err());
    let status = f.session.tasks.snapshot().await["steps"][0]["state"].clone();
    assert_eq!(status, "uncertain");
    let blocked = f.session.mcp_activity.action_blocked().await.is_some();
    f.close().await;
    assert!(blocked, "task=uncertain, but actor still owns input without observation");
}
#[tokio::test]
async fn legacy_read_only_wait_not_uncertain() {
    let reply = json!({"kind":"error","message":"Timed out"});
    let wait = act("phone_wait_for", json!({"text":"Missing"}), "find label");
    let f = LiveFixture::new_on(
        Platform::Android,
        vec![wait, done()],
        Script { actions: vec![reply].into(), ..Default::default() },
    )
    .await;
    let result = f.task().run().await;
    let status = f.session.tasks.snapshot().await["steps"][0]["state"].clone();
    let calls = f.input_ops();
    f.close().await;
    assert_eq!(status, "failed", "read-only wait became {status}, calls={calls:?}, outcome={result:?}");
    assert_eq!(calls, ["wait_for"]);
    assert_eq!(result.unwrap(), "verified");
}

#[tokio::test]
async fn explicit_top_level_unknown_prevents_legacy_typing_fallback() {
    let reply = json!({"kind":"error", "message":FOCUS_EN, "delivery":"unknown"});
    let f = LiveFixture::new(vec![typing(), tap()], Script { actions: vec![reply].into(), ..Default::default() }).await;
    assert!(f.task().run().await.is_err());
    assert_eq!(f.input_ops(), ["type_text"]);
    assert_eq!(f.session.tasks.snapshot().await["steps"][0]["state"], "uncertain");
    assert!(f.session.mcp_activity.action_blocked().await.is_some());
    f.close().await;
}

#[tokio::test]
async fn executing_checkpoint_failure_is_not_an_unknown_device_action() {
    let submit = act("phone_type_text", json!({"text":"draft","submit":true}), "Submit draft");
    let f = LiveFixture::new_on(Platform::Android, vec![submit], Script::default()).await;
    f.session.tasks.update("task", |t| t.state.auto_confirm = false).await.unwrap();
    let blocked = f._dir.path().join(phone_use_storage::FILE).with_extension("tmp");
    let approve = async {
        loop {
            let state = f.session.tasks.snapshot().await;
            if let Some(id) = state["confirmation"]["actionId"].as_str() {
                std::fs::create_dir(&blocked).unwrap();
                f.session.tasks.confirm("task", id, true).await.unwrap();
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(f.task().run(), approve) }).await.unwrap();
    let error = result.unwrap_err();
    assert!(error.message.contains("checkpoint"));
    std::fs::remove_dir(&blocked).unwrap();
    f.session.tasks.finish("task", TaskPhase::Failed, None, Some(error.message)).await;
    assert!(f.input_ops().is_empty());
    let history = f.session.tasks.store.as_ref().unwrap().0.history().await;
    assert_eq!(history["tasks"][0]["lastStep"], "failed");
    assert!(history["tasks"][0]["lastUncertainStep"].is_null());
    f.close().await;
}

#[tokio::test]
async fn stop_waiting_on_task_lock_preserves_an_already_received_success() {
    struct Paused(CancellationToken);
    impl TaskDevice for Paused {
        fn device_id(&self) -> &str {
            "fake-device"
        }
        fn platform(&self) -> Platform {
            Platform::Android
        }
        async fn observe(&self, _: bool, _: Option<crate::browser::GuardedRead>, _: CancellationToken) -> Result<Observation> {
            unreachable!()
        }
        async fn ready(&self, _: CancellationToken) -> Result<bool> {
            unreachable!()
        }
        async fn execute(&self, _: Value, dispatch: StepDispatch) -> Result<Value> {
            assert!(dispatch.submit(|| {}));
            self.0.cancelled().await;
            Ok(ok())
        }
    }
    let f = fixture(vec![], vec![], None, true).await;
    let acknowledge = CancellationToken::new();
    let mut worker = TaskLoop::new(
        &f.tasks,
        "session",
        "task",
        Paused(acknowledge.clone()),
        f.planner.clone(),
        vec![],
        vec![],
        f.cancel.clone(),
    );
    let action = worker.dispatch(tap(), "observation", json!({}), false);
    tokio::pin!(action);
    assert!(futures_util::poll!(&mut action).is_pending());
    let held = f.tasks.task.lock().await;
    let stop = f.tasks.stop("task");
    tokio::pin!(stop);
    assert!(futures_util::poll!(&mut stop).is_pending());
    acknowledge.cancel();
    assert!(futures_util::poll!(&mut action).is_pending());
    drop(held);
    let (stopped, _) = tokio::join!(stop, action);
    let snapshot = stopped.unwrap();
    assert_eq!(snapshot["state"], "stopped");
    assert_eq!(snapshot["steps"][0]["state"], "succeeded");
}

async fn assert_mcp_takeover_rejected(f: &LiveFixture) {
    let activity = &f.session.mcp_activity;
    let before = activity.snapshot().await;
    let observer = crate::mcp_activity::McpObserver::default();
    let error = activity.request_mcp_takeover("check".into(), &observer, CancellationToken::new()).await.unwrap_err();
    assert_eq!(error.status, 409);
    assert!(error.message.contains("Task owns session control"));
    assert_eq!(activity.snapshot().await, before);
    assert!(f.lease.as_ref().unwrap().valid(&f.session.control));
    assert!(!activity.needs_reobserve().await);
    let shot = f
        .session
        .execute_mcp_for(&phone_use_protocol::Request::Screenshot { region: None }, CancellationToken::new(), &observer)
        .await;
    assert_eq!(shot.unwrap_err().status, 409);
}

#[tokio::test]
async fn morecheck_mcp_handoff_while_task_awaits_reply() {
    let f = LiveFixture::new_on(
        Platform::Android,
        vec![json!({"type":"ask","question":"Which page?"}), done()],
        Script::default(),
    )
    .await;
    let answer = async {
        while f.session.tasks.snapshot().await["state"] != "awaiting_reply" {
            tokio::task::yield_now().await;
        }
        assert_mcp_takeover_rejected(&f).await;
        assert_eq!(f.session.tasks.snapshot().await["state"], "awaiting_reply");
        f.session.tasks.steer("task", "The second page").await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(Box::pin(f.task().run()), answer)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), "verified");
    assert_eq!(f.script.lock().unwrap().observation_grants, [true, true]);
    assert!(f.input_ops().is_empty());
    f.close().await;
}

#[tokio::test]
async fn guarded_home_still_needs_a_fresh_model_verification_on_every_platform() {
    for platform in [Platform::Ios, Platform::Android, Platform::Harmony] {
        let f = LiveFixture::new_on(platform, vec![done()], Script::default()).await;
        f.session.tasks.update("task", |t| t.state.instruction = "Go home".into()).await.unwrap();
        let mut task = f.task();
        task.guard_enabled = true;
        assert_eq!(task.run().await.unwrap(), "verified");
        assert_eq!(f.input_ops(), ["press_button"]);
        assert_eq!(f.script.lock().unwrap().observation_grants, [true,true]);
        assert_eq!(f.planner.0.histories.lock().unwrap().len(),1);
        f.close().await;
    }
}

#[tokio::test]
async fn calculator_launcher_proof_never_substitutes_for_a_fresh_native_panel() {
    for (platform, launcher, app) in [
        (Platform::Android, "com.miui.home", "com.miui.calculator"),
        (Platform::Ios, "com.apple.springboard", "com.apple.calculator"),
        (Platform::Harmony, "com.ohos.launcher", "com.huawei.hmos.calculator"),
    ] {
        let script = Script { foreground_reads: [launcher.into(), app.into()].into(), ..Default::default() };
        let mut f = LiveFixture::new_on(platform, vec![tap()], script).await;
        Arc::get_mut(&mut f.planner.0).unwrap().hybrid = true;
        f.session.tasks.update("task", |t| t.state.instruction = "打开计算器，清零，计算 2×3".into()).await.unwrap();
        let mut task = f.task();
        task.guard_enabled = true;
        assert!(task.run().await.unwrap_err().message.contains("无法核实计算器"));
        assert_eq!(f.input_ops(), ["launch_app"]);
        assert!(f.planner.0.histories.lock().unwrap().is_empty());
        let reads = f.script.lock().unwrap().guard_refs.clone();
        assert_eq!(reads.len(), 2);
        assert_ne!(reads[0].1, reads[1].1);
        f.close().await;
    }
}

#[tokio::test]
async fn guarded_navigation_verifies_exact_bundles_and_never_executes_a_second_plan() {
    for (platform, goal, target, expected) in [
        (Platform::Ios, "打开时钟", "com.apple.mobiletimer", "已确认时钟在前台。"),
        (Platform::Ios, "open settings", "com.apple.Preferences", "Verified Settings is in the foreground."),
        (Platform::Harmony, "打开设置", "com.huawei.hmos.settings", "已确认设置在前台。"),
    ] {
        let script = Script { foreground_reads: [format!("{target}.other"), target.into()].into(), ..Default::default() };
        let f = LiveFixture::new_on(platform, vec![], script).await;
        f.session.tasks.update("task", |t| t.state.instruction = goal.into()).await.unwrap();
        let mut task = f.task();
        task.guard_enabled = true;
        assert_eq!(task.run().await.unwrap(),expected);
        assert_eq!(f.input_ops(), ["launch_app"]);
        assert_eq!(f.script.lock().unwrap().observation_grants,[true,true]);
        assert!(f.planner.0.histories.lock().unwrap().is_empty());
        f.close().await;
    }
    let script = Script {
        foreground_reads: ["com.apple.springboard".into(), "com.apple.Preferences".into()].into(),
        actions: [json!({"kind":"text","text":"System dialog", "outcome":{"alert_reported":true}})].into(),
        ..Default::default()
    };
    let f = LiveFixture::new(vec![tap()], script).await;
    f.session.tasks.update("task", |t| t.state.instruction = "打开设置".into()).await.unwrap();
    let mut task = f.task();
    task.guard_enabled = true;
    assert!(task.run().await.unwrap_err().message.contains("不会重复操作"));
    assert_eq!(f.input_ops(), ["launch_app"]);
    assert_eq!(f.planner.0.histories.lock().unwrap().len(),1);
    f.close().await;
}

#[tokio::test]
async fn frame_guard_rebinds_after_apple_recovery_and_harmony_context_loss() {
    for platform in [Platform::Ios, Platform::Harmony] {
        let mut script = Script::default();
        script.actions.push_back(if platform == Platform::Ios { unknown() } else {
            serde_json::to_value(phone_use_protocol::Response::execution_error(phone_use_protocol::ExecutionError::new(
                phone_use_protocol::ErrorCode::ContextChanged,phone_use_protocol::Delivery::NotSent,
                phone_use_protocol::FailureStage::Preflight,Default::default()))).unwrap()
        });
        let f = LiveFixture::new_on(platform, vec![tap(),tap(),done()], script).await;
        let mut task = f.task(); task.guard_enabled = true;
        assert_eq!(task.run().await.unwrap(), "verified");
        let refs = f.script.lock().unwrap().guard_refs.clone();
        assert_eq!(refs.iter().map(|r|r.0.as_str()).collect::<Vec<_>>(),["observe","tap","observe","tap","observe"]);
        assert_eq!(refs[0].1,refs[1].1);
        assert_eq!(refs[2].1,refs[3].1);
        assert_ne!(refs[1].1,refs[2].1);
        assert_ne!(refs[3].1,refs[4].1);
        f.close().await;
    }
}
