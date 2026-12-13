//! Rust CLI fixtures. Record observable requests outside the bridge work
//! directory so the tests can also check that the bridge cleans it up.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::process::{self, Command};
use std::{env, thread, time::Duration};

struct Agent {
    path: PathBuf,
    args: Vec<String>,
    out: File,
}

#[test]
#[ignore = "entry point for the fake agent executable"]
fn run() {
    let Ok(fd) = env::var("FAKE_OUTPUT") else { return };
    let mut agent = Agent {
        path: PathBuf::from(env::var_os("FAKE_ARG_0").unwrap()),
        args: (1..).map_while(|i| env::var(format!("FAKE_ARG_{i}")).ok()).collect(),
        // SAFETY: launcher.rs transfers ownership of its duplicate of stdout.
        out: unsafe { File::from_raw_fd(fd.parse().unwrap()) },
    };
    agent.record("spawn", json!(agent.args));
    match agent.args[0].as_str() {
        "exec" => agent.exec(),
        "app-server" => agent.app_server(),
        "-p" => agent.claude(),
        other => panic!("unexpected invocation {other}"),
    }
}

fn image(path: &str) -> Value {
    json!({"path":path, "bytes":fs::read(path).unwrap()})
}

fn messages() -> impl Iterator<Item = Value> {
    io::stdin().lock().lines().map(|line| serde_json::from_str(&line.unwrap()).unwrap())
}

impl Agent {
    fn arg(&self, flag: &str) -> Option<&str> {
        self.args.windows(2).find(|pair| pair[0] == flag).map(|pair| pair[1].as_str())
    }

    fn record(&self, name: &str, data: Value) {
        let path = self.path.with_file_name("events");
        let mut file = OpenOptions::new().create(true).append(true).open(path).unwrap();
        let event = json!({"name":name,"pid":process::id(),"data":data});
        file.write_all(format!("{event}\n").as_bytes()).unwrap();
    }

    fn send(&mut self, message: Value) {
        writeln!(self.out, "{message}").unwrap();
    }

    fn simulate_failure(&mut self, model: &str) {
        match model {
            "failure" => {
                eprintln!("SECRET AUTH PAYLOAD");
                process::exit(1);
            }
            "overflow" | "stderr-overflow" => {
                if model == "overflow" {
                    self.out.write_all(&vec![b'x'; 1024 * 1024 + 1]).unwrap();
                } else {
                    eprintln!("{}", "SECRET".repeat(200_000));
                }
                // An unterminated stream must hit the bound before EOF.
                thread::sleep(Duration::from_secs(20));
            }
            "sleep" | "descendant" => {
                let child = if model == "descendant" {
                    // The test observes EOF on this pipe even if PID 1 leaves
                    // an orphaned grandchild as a zombie in a CI container.
                    let pipe = std::os::unix::net::UnixStream::connect(self.path.with_file_name("child.sock")).unwrap();
                    let fd: std::os::fd::OwnedFd = pipe.into();
                    Some(Command::new(&self.path).arg("descendant").stdin(fd).spawn().unwrap())
                } else {
                    None
                };
                self.record("blocked", json!(child.as_ref().map(process::Child::id)));
                thread::sleep(Duration::from_secs(20));
                if let Some(mut child) = child {
                    let _ = child.wait();
                }
            }
            _ => (),
        }
    }

    fn claude(&mut self) {
        let model = self.arg("--model").unwrap().to_owned();
        let file = self.arg("--system-prompt-file").map(str::to_owned);
        let system = match &file {
            Some(path) => fs::read_to_string(path).unwrap(),
            None => self.arg("--system-prompt").unwrap().to_owned(),
        };
        for (turn, message) in messages().enumerate() {
            if model == "contract[1m]" {
                // Count the actual wire bytes, never log the large fixture.
                let bytes: usize = message["message"]["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v["source"]["data"].as_str())
                    .map(str::len)
                    .sum();
                let reply = json!({"type":"done", "message":bytes.to_string()});
                self.send(json!({"type":"result","result":reply.to_string()}));
                continue;
            }
            self.record("message", message.clone());
            self.simulate_failure(&model);
            if message["message"]["content"].as_array().unwrap().iter().any(|item| item["text"] == "BLOCK") {
                self.simulate_failure("sleep");
            }
            self.send(json!({"type":"system","subtype":"init"}));
            let reply = json!({
                "pid":process::id(),"args":self.args,"message":message,"cwd":env::current_dir().unwrap(),
                "nested":[env::var("CLAUDECODE").ok(),env::var("CLAUDE_CODE_ENTRYPOINT").ok()],
                "auth":env::var("BRIDGE_TEST_AUTH").ok(),"system_file":file,"system":system,
            });
            let event = match model.as_str() {
                "contract" => json!({"type":"result","result":r#"{"type":"done","message":"fixture completed"}"#}),
                "quota-always" => json!({"type":"result","is_error":true,"errors":["429 capacity"]}),
                "quota-followup" if turn == 1 => json!({"type":"result","is_error":true,"result":"RESOURCE_EXHAUSTED"}),
                "quota-once" if File::create_new(self.path.with_file_name("quota")).is_ok() => {
                    json!({"type":"result","is_error":true,"result":"Rate Limit"})
                }
                "error-result" => json!({"type":"result","is_error":true,"result":"SECRET failure"}),
                "error-subtype" => json!({"type":"result","subtype":"error_max_turns","result":"{}"}),
                "retry" if turn == 0 => json!({"type":"result","result":"I will tap the button now."}),
                "never" => json!({"type":"result","result":"not json\n".repeat(300)}),
                "array" => json!({"type":"result","result":"[]"}),
                "prose" => json!({"type":"result","result":format!("Here is the next step:\n{reply}\nGood luck.")}),
                "fence" => json!({"type":"result","result":format!("```json\n{reply}\n```")}),
                _ => json!({"type":"result","result":reply.to_string()}),
            };
            self.send(event);
        }
    }

    fn exec(&mut self) {
        let mut prompt = String::new();
        io::stdin().read_to_string(&mut prompt).unwrap();
        self.record("exec", json!({"args":self.args,"prompt":prompt}));
        let model = self.arg("-m").unwrap_or("default").to_owned();
        self.simulate_failure(&model);
        let thread = if let Some(id) = self.arg("resume") {
            if model == "flaky" {
                process::exit(1);
            }
            id.to_owned()
        } else {
            let id = format!("thread-{}", process::id());
            self.send(json!({"type":"thread.started","thread_id":id}));
            id
        };
        if model == "empty" {
            return;
        }
        let images: Vec<_> = self.args.windows(2).filter(|pair| pair[0] == "-i").map(|pair| image(&pair[1])).collect();
        let reply = json!({"args":self.args,"prompt":prompt,"thread":thread,"images":images});
        let text = match model.as_str() {
            "contract" => r#"{"type":"done","message":"fixture completed"}"#.into(),
            "prose" => format!("Action:\n```json\n{reply}\n```"),
            "invalid" => "SECRET invalid".to_string(),
            _ => reply.to_string(),
        };
        self.send(json!({"type":"item.completed","item":{"type":"agent_message","text":text}}));
        if model == "failed" {
            self.send(json!({"type":"turn.failed","message":"SECRET"}));
        } else {
            self.send(json!({"type":"turn.completed"}));
        }
    }

    fn complete(&mut self, thread: &str, turn: &str, status: &str, reply: Option<Value>) {
        if let Some(reply) = reply {
            self.send(json!({"method":"item/completed","params":{"threadId":thread,"turnId":turn,
                "item":{"type":"agentMessage","text":reply.to_string()}}}));
        }
        self.send(json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":status}}}));
    }

    fn app_server(&mut self) {
        let mut threads = HashMap::new();
        let mut pending = HashMap::<String, String>::new();
        let mut uncooperative = HashMap::<String, Option<String>>::new();
        let mut turns = 0;
        for msg in messages() {
            let id = &msg["id"];
            let params = &msg["params"];
            let method = msg["method"].as_str().unwrap();
            self.record(method, params.clone());
            match method {
                "initialize" if fs::remove_file(self.path.with_file_name("hang-once")).is_ok() => continue,
                "thread/archive" => match uncooperative.get(params["threadId"].as_str().unwrap()) {
                    Some(Some(_)) => continue, // Hang both interrupt and archive.
                    Some(None) => self.send(json!({"id":id,"error":{"code":-32000,"message":"Turn still running"}})),
                    None => self.send(json!({"id":id,"result":{}})),
                },
                "initialize" | "thread/unsubscribe" => self.send(json!({"id":id,"result":{}})),
                "initialized" => (),
                "thread/start" => {
                    let thread = format!("thread-{}-{}", process::id(), threads.len() + 1);
                    threads.insert(thread.clone(), params.clone());
                    self.send(json!({"id":id,"result":{"thread":{"id":thread}}}));
                }
                "turn/interrupt" => {
                    let thread = params["threadId"].as_str().unwrap();
                    if let Some(turn) = uncooperative.get(thread) {
                        assert_eq!(params["turnId"], turn.as_ref().unwrap().as_str());
                        continue;
                    }
                    self.send(json!({"id":id,"result":{}}));
                    if let Some(turn) = pending.remove(thread) {
                        assert_eq!(params["turnId"], turn);
                        self.complete(thread, &turn, "interrupted", None);
                    }
                }
                "turn/start" => {
                    let thread = params["threadId"].as_str().unwrap();
                    let input = params["input"].as_array().unwrap();
                    assert_eq!(input[0]["type"], "text");
                    let text = input[0]["text"].as_str().unwrap();
                    if text.contains("CRASH") {
                        process::exit(1);
                    }
                    turns += 1;
                    let turn = format!("turn-{turns}");
                    if text.contains("MISSING_ID") {
                        self.send(json!({"id":id,"result":{"turn":{}}}));
                        continue;
                    }
                    let ack = json!({"id":id,"result":{"turn":{"id":turn}}});
                    if text.contains("NO_ACK") || text.contains("HANG_INTERRUPT") {
                        let acknowledged = text.contains("HANG_INTERRUPT");
                        if acknowledged {
                            self.send(ack);
                        }
                        uncooperative.insert(thread.to_owned(), acknowledged.then(|| turn.clone()));
                        self.record("blocked", json!({"threadId":thread,"turnId":turn}));
                        continue;
                    }
                    if text.contains("LATE_ACK") {
                        pending.insert(thread.to_owned(), turn.clone());
                        self.record("blocked", json!({"threadId":thread,"turnId":turn}));
                        super::wait_for("ack release", || self.path.with_file_name("ack").exists());
                        self.send(ack);
                        continue;
                    }
                    self.send(ack);
                    if text.contains("SLOW") || text.contains("STUCK") {
                        if text.contains("SLOW") {
                            pending.insert(thread.to_owned(), turn.clone());
                        }
                        self.record("blocked", json!({"threadId":thread,"turnId":turn}));
                        continue;
                    }
                    if text.contains("STALE") {
                        self.complete(thread, "old-turn", "completed", Some(json!({"stale":true})));
                    }
                    let images: Vec<_> = input[1..]
                        .iter()
                        .map(|item| {
                            assert_eq!(item["type"], "localImage");
                            image(item["path"].as_str().unwrap())
                        })
                        .collect();
                    let reply = json!({"pid":process::id(), "args":self.args, "start":threads.get(thread),
                        "thread":thread, "text":text, "model":params["model"], "effort":params["effort"], "images":images});
                    self.send(json!({"method":"item/started","params":{"threadId":thread,"turnId":turn,"item":{"type":"reasoning"}}}));
                    let status = if text.contains("FAIL") { "failed" } else { "completed" };
                    let reply = if params["model"] == "contract" {
                        json!({"type":"done","message":"fixture completed"})
                    } else {
                        reply
                    };
                    if text.contains("HOLD") {
                        let mut writer =
                            Agent { path: self.path.clone(), args: vec![], out: self.out.try_clone().unwrap() };
                        let thread_id = thread.to_owned();
                        self.record("held", json!({"threadId":thread,"turnId":turn}));
                        thread::spawn(move || {
                            super::wait_for("turn release", || writer.path.with_file_name("release").exists());
                            writer.complete(&thread_id, &turn, "completed", Some(reply));
                        });
                    } else {
                        self.complete(thread, &turn, status, (!text.contains("EMPTY")).then_some(reply));
                    }
                }
                _ => panic!("unexpected RPC {method}"),
            }
        }
    }
}
