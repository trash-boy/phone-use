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
        let serial = if platform == Platform::Android { "android:AI_TEST" } else { SERIAL };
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
                let result = {
                    let mut state = state.lock().unwrap();
                    if op == "observe" {
                        state.observation_grants.push(envelope["control"]["inputBlocked"] == true);
                        state.observations.pop_front().unwrap_or_else(|| json!({"kind":"text","text":json!({
                            "deviceId":if state.foreign_after_action && !state.inputs.is_empty() { "another-device" } else { serial },
                            "imageBase64":"AQID", "caption":"fresh 390x844 points", "elementsText":""
                        }).to_string()}))
                    } else if op == "status" {
                        json!({"kind":"text","text":json!({"taps":state.inputs.iter().filter(|op| *op == "tap").count()}).to_string()})
                    } else if op == "screenshot" {
                        json!({"kind":"image","jpeg_base64":"AQID","caption":"fresh 390x844 points"})
                    } else {
                        state.inputs.push(op.into());
                        state.actions.pop_front().unwrap_or_else(ok)
                    }
                };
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
            observations: if initial { vec![unavailable()] } else { vec![json!({"kind":"text","text":json!({"deviceId":SERIAL,"imageBase64":"AQID","caption":"initial 390x844 points","elementsText":""}).to_string()}), unavailable()] }.into(),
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
    let initial = json!({"kind":"text","text":json!({"deviceId":SERIAL,"imageBase64":"AQID","caption":"initial 390x844 points","elementsText":""}).to_string()});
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
            f.cancel.clone(),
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
    let refused = task.device.execute(tap(), f.cancel.clone()).await.unwrap();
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
