//! Runs workflows through the command line with the real Pi. The model is a
//! scripted server on this machine, so nothing here needs a login or network.

use anyhow::{Context, Result, bail, ensure};
use pinode::sys::git;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

/// What the model does when asked next.
enum Reply {
    Call(&'static str, Value),
    /// The same, paid for with extra usage.
    Extra(&'static str, Value),
    Stream,
    Refuse,
}

struct Lab {
    root: TempDir,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

const MARKER: &str = "OUTSIDE_RULE_MARKER";

impl Lab {
    fn new(nodes: Value) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let replies: Arc<Mutex<VecDeque<Reply>>> = Arc::default();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let port = serve(replies.clone(), requests.clone())?;

        // Rules in every place Pi normally reads them from. Runs live under
        // `home`, so `dir` is one of the parent directories.
        for name in ["SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md"] {
            write(&dir.join("profile").join(name), MARKER)?;
        }
        write(&dir.join("AGENTS.md"), MARKER)?;
        write(&dir.join("CLAUDE.md"), MARKER)?;
        write(&dir.join("product/AGENTS.md"), MARKER)?;
        write(
            &dir.join("profile/models.json"),
            &json!({"providers": {"local": {
                "baseUrl": format!("http://127.0.0.1:{port}"),
                "api": "anthropic-messages",
                "apiKey": "test",
                "models": [{"id":"scripted","cost":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0}}],
            }}})
            .to_string(),
        )?;

        write(&dir.join("product/greeting.txt"), "before\n")?;
        let product = dir.join("product");
        git(&product, &["init"])?;
        git(&product, &["add", "-A"])?;
        git(
            &product,
            &[
                "-c",
                "user.name=PiNode",
                "-c",
                "user.email=pinode@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "Initial test product",
            ],
        )?;
        write(&dir.join("requirement.md"), "# 换一句问候\n改成 hello\n")?;
        for node in nodes.as_array().context("nodes")? {
            let id = node["id"].as_str().context("id")?;
            write(&dir.join(format!("workflow/nodes/{id}.md")), "按需求做")?;
        }
        write(
            &dir.join("workflow/workflow.json"),
            &json!({
                "format": 1,
                "name": "测试流程",
                "agent": {"executor":"pi","model":"local/scripted","effort":"off"},
                "env": {"LAB_CACHE": "{cache}/x"},
                "commands": {
                    "has-hello": ["git","grep","--no-index","-q","hello","greeting.txt"],
                    "version": ["git","--version"],
                    // Synchronize with the child itself. A fixed timer could fire
                    // before a busy test host got to the stop/kill command.
                    "slow": ["node","-e", r#"
                        const fs = require('fs'), lab = '../../../../';
                        fs.writeFileSync('../started', '');
                        const timer = setInterval(() => {
                            if (!fs.existsSync(lab + 'release')) return;
                            clearInterval(timer);
                            fs.writeFileSync(lab + 'late.txt', '');
                        }, 30);
                        setTimeout(() => process.exit(1), 45000).unref();
                    "#],
                },
                "nodes": nodes,
            })
            .to_string(),
        )?;
        Ok(Self {
            root,
            replies,
            requests,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn script(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_with(["--json", "flow"], args)
    }

    fn command_with(&self, front: [&str; 2], args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pinode-cli"));
        cmd.args(front)
            .args(args)
            .current_dir(self.root.path())
            .env("PINODE_FLOW_HOME", self.path("home"))
            .env("PI_CODING_AGENT_DIR", self.path("profile"))
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        cmd
    }

    fn invoke(&self, args: &[&str], code: i32) -> Result<Value> {
        let output = self.command(args).output()?;
        ensure!(
            output.status.code() == Some(code),
            "{args:?} → {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    /// What the command prints without `--json`.
    fn text(&self, args: &[&str]) -> Result<String> {
        let output = self.command_with(["flow", args[0]], &args[1..]).output()?;
        ensure!(output.status.success(), "{args:?} → {}", output.status);
        Ok(String::from_utf8(output.stdout)?)
    }

    fn start(&self, code: i32) -> Result<Value> {
        self.invoke(&START, code)
    }

    /// Starts a run in the background and returns once its first node is busy.
    fn start_slow(&self, run: &str, activity: &str) -> Result<Child> {
        let child = self.command(&START).stdout(Stdio::null()).spawn()?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if let Ok(shown) = self.invoke(&["show", run], 0)
                && shown["nodes"][0]["latest"]["activity"] == activity
                && self.path(&format!("home/runs/{run}/started")).exists()
            {
                return Ok(child);
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("运行 {run} 没有开始")
    }
}

const START: [&str; 6] = [
    "start",
    "workflow",
    "--product",
    "product",
    "--requirement",
    "requirement.md",
];

fn write(path: &Path, text: &str) -> Result<()> {
    fs::create_dir_all(path.parent().context("目录")?)?;
    Ok(fs::write(path, text)?)
}

/// Answers model requests from the script and records what was asked.
fn serve(replies: Arc<Mutex<VecDeque<Reply>>>, requests: Arc<Mutex<Vec<Value>>>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                line.clear();
            }
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                continue;
            }
            requests
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap_or_default());
            let response = match replies.lock().unwrap().pop_front() {
                Some(Reply::Call(tool, input)) => stream_call(tool, input, "", false),
                Some(Reply::Stream) => stream_call("run_command", json!({"name":"slow"}), "", true),
                Some(Reply::Extra(tool, input)) => stream_call(
                    tool,
                    input,
                    "anthropic-ratelimit-unified-overage-in-use: true\r\n",
                    false,
                ),
                Some(Reply::Refuse) | None => {
                    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"scripted refusal"}}"#;
                    format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
            };
            let _ = reader.get_mut().write_all(response.as_bytes());
        }
    });
    Ok(port)
}

fn stream_call(tool: &str, input: Value, headers: &str, stream: bool) -> String {
    let mut events = vec![
        json!({"type":"message_start","message":{"id":"m","type":"message","role":"assistant",
            "model":"scripted","content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":1000,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":format!("call_{tool}"),"name":tool,"input":{}}}),
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"input_json_delta","partial_json":input.to_string()}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},
            "usage":{"output_tokens":10}}),
        json!({"type":"message_stop"}),
    ];
    if stream {
        for event in &mut events[1..4] {
            event["index"] = json!(2);
        }
        events.splice(1..1,[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"检查需求"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"OMIT_SIGNATURE"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"开始"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"检查"}}),
            json!({"type":"content_block_stop","index":1}),
        ]);
    }
    let mut text = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{headers}connection: close\r\n\r\n"
    );
    for event in events {
        text.push_str(&format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        ));
    }
    text
}

fn implement() -> Value {
    json!({"id":"implement","title":"实现","kind":"agent","reads":["run.requirement"],
        "writes":true,"commands":["version"],"gives":{"summary":"改了什么","message":"提交说明"}})
}

fn deliver() -> Reply {
    Reply::Call("deliver", json!({"summary":"改好了","message":"换问候"}))
}

#[test]
fn agent_changes_the_copy_within_its_limits_and_a_command_checks_it() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version","has-hello"]},
    ]))?;
    let secret = lab.path("secret.txt");
    write(&secret, "secret")?;
    let escaped = lab.path("escaped.txt");
    lab.script([
        Reply::Call("read", json!({"path": secret})),
        Reply::Call("write", json!({"path": escaped, "content": "x"})),
        Reply::Call("write", json!({"path": ".git", "content": "x"})),
        Reply::Call("bash", json!({"command": "echo hi"})),
        Reply::Call("run_command", json!({"name": "version"})),
        Reply::Call(
            "write",
            json!({"path": "greeting.txt", "content": "hello\n"}),
        ),
        Reply::Call("deliver", json!({"summary": "只交了一半"})),
        deliver(),
    ]);
    let run = lab.start(0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert!(run["cost"].as_f64().unwrap() > 0.);
    assert!(!escaped.exists());
    assert_eq!(
        fs::read_to_string(lab.path("product/greeting.txt"))?,
        "before\n"
    );

    let step = lab.invoke(&["show", "1", "implement"], 0)?["steps"][0].clone();
    assert_eq!(step["denied"].as_array().unwrap().len(), 4, "{step}");
    assert_eq!(step["inputs"][0]["name"], "run.requirement");
    let output = |name: &str| {
        step["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == name)
            .map(|o| o["text"].as_str().unwrap().to_owned())
            .unwrap()
    };
    assert_eq!(output("summary"), "改好了");
    assert!(output("changes").contains("+hello"));
    let check = lab.invoke(&["show", "1", "check"], 0)?;
    assert!(
        check["steps"][0]["outputs"][0]["text"]
            .as_str()
            .unwrap()
            .contains("git version")
    );

    let requests = lab.requests.lock().unwrap();
    assert_eq!(requests.len(), 8);
    for request in requests.iter() {
        assert!(!request.to_string().contains(MARKER));
        assert!(!request.to_string().contains("secret\\n"));
    }
    assert!(requests[0].to_string().contains("改成 hello"));
    // The branch to deliver holds no snapshot commits.
    let range = git(
        &lab.path("product"),
        &["rev-list", "--count", "HEAD..pinode/run-1"],
    )?;
    assert_eq!(range, "0");
    Ok(())
}

#[test]
fn list_shows_each_run_with_its_total_usage_and_cost() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version"]},
    ]))?;
    assert_eq!(lab.text(&["list"])?.trim(), "还没有运行");
    lab.script([
        Reply::Call(
            "write",
            json!({"path": "greeting.txt", "content": "hello\n"}),
        ),
        deliver(),
    ]);
    let shown = lab.start(0)?;
    let listed = lab.invoke(&["list"], 0)?;
    let run = &listed["runs"][0];
    assert_eq!(run["id"], 1);
    assert_eq!(run["status"], "完成");
    assert_eq!(run["cost"], shown["cost"]);
    assert!(run["cost"].as_f64().unwrap() > 0.);

    let steps = lab.invoke(&["show", "1", "implement"], 0)?;
    let steps = steps["steps"].as_array().unwrap();
    let sum = |key: &str| {
        steps
            .iter()
            .map(|s| s["usage"][key].as_u64().unwrap_or(0))
            .sum::<u64>()
    };
    let usage = &run["usage"];
    assert_eq!(usage["input"], 2000);
    assert_eq!(usage["input"], sum("input"));
    assert_eq!(usage["output"], sum("output"));
    assert_eq!(usage["cache_read"], sum("cache_read"));
    assert_eq!(usage["cache_write"], sum("cache_write"));
    let total: u64 = ["input", "output", "cache_read", "cache_write"]
        .iter()
        .map(|key| usage[key].as_u64().unwrap())
        .sum();
    assert_eq!(usage["total"], total);

    let text = lab.text(&["list"])?;
    assert!(text.contains("用量 2,0"), "{text}");
    assert!(text.contains("费用 $"), "{text}");
    Ok(())
}

#[test]
fn list_shows_zero_usage_for_runs_without_agents() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"check","title":"检查","kind":"command","run":["version"]},
    ]))?;
    lab.start(0)?;
    let listed = lab.invoke(&["list"], 0)?;
    let run = &listed["runs"][0];
    assert_eq!(run["cost"], 0.);
    assert_eq!(
        run["usage"],
        json!({"input":0,"output":0,"cache_read":0,"cache_write":0,"total":0})
    );
    let text = lab.text(&["list"])?;
    assert!(text.contains("用量 0 · 费用 $0.0000"), "{text}");
    Ok(())
}

/// An implement node whose agent hands concrete jobs to a worker.
fn supervised() -> Value {
    let mut node = implement();
    node["agent"] = json!({
        "executor": "pi", "model": "local/scripted", "effort": "off",
        "worker": {"model": "local/scripted", "effort": "off"},
    });
    node
}

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

#[test]
fn the_agent_hands_a_job_to_a_worker_and_both_are_counted() -> Result<()> {
    let lab = Lab::new(json!([supervised()]))?;
    lab.script([
        Reply::Call(
            "dispatch",
            json!({"task": "把 greeting.txt 改成 hello", "writes": true, "commands": ["version"]}),
        ),
        // The worker's turn.
        Reply::Call(
            "write",
            json!({"path": "greeting.txt", "content": "hello\n"}),
        ),
        Reply::Call("deliver", json!({"result": "改好了"})),
        deliver(),
    ]);
    let run = lab.start(0)?;
    let worktree = PathBuf::from(run["worktree"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(worktree.join("greeting.txt"))?,
        "hello\n"
    );

    let requests = lab.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(tool_names(&requests[0]).contains(&"dispatch"));
    // The worker gets the job, its limits and nothing else, and cannot hand on.
    let worker = requests[1].to_string();
    assert!(worker.contains("把 greeting.txt 改成 hello"));
    assert!(worker.contains("你是工人"));
    assert!(!worker.contains("按需求做"));
    let names = tool_names(&requests[1]);
    for expected in ["write", "run_command", "deliver"] {
        assert!(names.contains(&expected), "{names:?}");
    }
    assert!(!names.contains(&"dispatch"));
    // The agent hears what the worker made of it.
    assert!(requests[3].to_string().contains("改好了"));
    drop(requests);

    let step = &lab.invoke(&["show", "1", "implement"], 0)?["steps"][0];
    let usage = &step["usage"];
    assert_eq!(usage["input"], 4000);
    assert_eq!(usage["workers"].as_array().unwrap().len(), 1);
    assert_eq!(usage["workers"][0]["model"], "local/scripted");
    assert_eq!(usage["workers"][0]["input"], 2000);
    assert!(usage["cost"].as_f64().unwrap() > usage["workers"][0]["cost"].as_f64().unwrap());
    let dir = PathBuf::from(step["dir"].as_str().unwrap()).join("workers/1");
    assert_eq!(
        fs::read_to_string(dir.join("task.md"))?,
        "把 greeting.txt 改成 hello"
    );
    assert_eq!(fs::read_to_string(dir.join("result.md"))?, "改好了");

    // The run's total counts the worker too, and the text lists it apart.
    assert_eq!(lab.invoke(&["list"], 0)?["runs"][0]["usage"]["input"], 4000);
    let text = lab.text(&["show", "1", "implement"])?;
    assert!(text.contains("  工人 1 · local/scripted · 2,0"), "{text}");
    Ok(())
}

#[test]
fn a_worker_gets_no_more_than_its_node_allows() -> Result<()> {
    // The node cannot write and may only run `version`.
    let mut node = supervised();
    node["writes"] = json!(false);
    let lab = Lab::new(json!([node]))?;
    lab.script([
        Reply::Call("dispatch", json!({"task": "改文件", "writes": true})),
        Reply::Call(
            "dispatch",
            json!({"task": "跑命令", "commands": ["has-hello"]}),
        ),
        deliver(),
    ]);
    lab.start(0)?;
    let requests = lab.requests.lock().unwrap();
    // Neither job reached a worker: only the agent asked the model.
    assert_eq!(requests.len(), 3);
    assert!(requests[1].to_string().contains("不能修改文件"));
    // A command outside the node's list is already refused by the tool's own
    // argument check.
    assert!(
        requests[2]
            .to_string()
            .contains("expected one of [\\\"version\\\"]")
    );
    Ok(())
}

#[test]
fn a_failed_worker_tells_the_agent_why_and_extra_usage_ends_the_step() -> Result<()> {
    let lab = Lab::new(json!([supervised()]))?;
    lab.script([
        Reply::Call("dispatch", json!({"task": "改问候"})),
        Reply::Refuse,
        deliver(),
    ]);
    let run = lab.start(0)?;
    assert_eq!(run["run"]["status"], "完成");
    {
        let requests = lab.requests.lock().unwrap();
        let answer = requests[2].to_string();
        assert!(
            answer.contains("工人没有完成") && answer.contains("scripted refusal"),
            "{answer}"
        );
    }
    let usage = &lab.invoke(&["show", "1", "implement"], 0)?["steps"][0]["usage"];
    assert_eq!(usage["workers"].as_array().unwrap().len(), 1);

    lab.script([
        Reply::Call("dispatch", json!({"task": "改问候"})),
        Reply::Extra(
            "write",
            json!({"path": "greeting.txt", "content": "hello\n"}),
        ),
    ]);
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "额外用量");
    Ok(())
}

#[test]
fn without_a_worker_the_agent_has_no_dispatch() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    lab.script([deliver()]);
    lab.start(0)?;
    let requests = lab.requests.lock().unwrap();
    assert!(!tool_names(&requests[0]).contains(&"dispatch"));
    assert!(!requests[0].to_string().contains("dispatch"));
    Ok(())
}

#[test]
fn model_errors_and_extra_usage_interrupt_the_run() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    lab.script([Reply::Refuse]);
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "中断");
    let reason = run["nodes"][0]["latest"]["reason"].as_str().unwrap();
    assert!(reason.contains("scripted refusal"), "{reason}");
    let trace = lab.invoke(&["show", "1", "--events"], 0)?;
    assert!(
        trace["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "error" && e["payload"]["message"] == reason)
    );
    // A failed model is not asked to deliver.
    assert_eq!(lab.requests.lock().unwrap().len(), 1);

    lab.script([Reply::Extra(
        "write",
        json!({"path": "greeting.txt", "content": "hello\n"}),
    )]);
    let run = lab.start(3)?;
    assert_eq!(run["run"]["id"], 2);
    assert_eq!(run["run"]["wait"], "额外用量");
    assert_eq!(lab.requests.lock().unwrap().len(), 2);

    lab.script([
        Reply::Extra(
            "write",
            json!({"path": "greeting.txt", "content": "hello\n"}),
        ),
        deliver(),
    ]);
    let run = lab.invoke(&["resume", "2", "--allow-extra-usage"], 0)?;
    assert_eq!(run["run"]["status"], "完成");
    Ok(())
}

#[test]
fn rejected_work_goes_back_with_feedback_until_attempts_run_out() -> Result<()> {
    let mut work = implement();
    work["reads"] = json!(["run.requirement", "plan.text", "approve.comment"]);
    let lab = Lab::new(json!([
        {"id":"plan","title":"方案","kind":"agent","reads":["run.requirement"],"gives":{"text":"方案"}},
        {"id":"approve","title":"确认","kind":"human","reads":["plan.text"],
         "on_fail":{"goto":"plan","max":2,"send":["approve.comment"]}},
        work,
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version","has-hello"],
         "on_fail":{"goto":"implement","max":1,"send":["check.log"]}},
    ]))?;
    let plan = |text: &str| Reply::Call("deliver", json!({"text": text}));
    let greet = |text: &str| {
        [
            Reply::Call("write", json!({"path": "greeting.txt", "content": text})),
            deliver(),
        ]
    };
    let asked = |index: usize| lab.requests.lock().unwrap()[index].to_string();

    lab.script([plan("第一版方案")]);
    assert_eq!(lab.start(3)?["run"]["wait"], "确认");
    let todo = lab.invoke(&["todo"], 0)?;
    assert_eq!(todo["items"][0]["materials"][0]["name"], "plan.text");
    lab.invoke(&["resume", "1"], 1)?;
    lab.invoke(&["decide", "1", "reject"], 1)?;

    lab.script([plan("第二版方案")]);
    lab.invoke(&["decide", "1", "reject", "--note", "语气要礼貌"], 3)?;
    assert!(!asked(0).contains("语气要礼貌"));
    assert!(asked(1).contains("语气要礼貌"));

    lab.script(greet("hi"));
    lab.script(greet("hey"));
    let run = lab.invoke(&["decide", "1", "pass", "--note", "可以做了"], 3)?;
    assert_eq!(run["run"]["wait"], "回边用完");
    assert!(asked(2).contains("第二版方案") && asked(2).contains("可以做了"));
    assert!(!asked(2).contains("git version"));
    assert!(asked(4).contains("git version") && asked(4).contains("has-hello 退出码 1"));

    lab.invoke(&["resume", "1"], 1)?;
    lab.script(greet("hello"));
    let run = lab.invoke(&["resume", "1", "--more", "1"], 0)?;
    let attempts: Vec<_> = run["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["latest"]["attempt"].as_i64().unwrap())
        .collect();
    assert_eq!(attempts, [2, 2, 3, 3]);
    assert_eq!(run["nodes"][3]["loops"], json!({"used": 2, "allowed": 2}));
    assert_eq!(lab.invoke(&["todo"], 0)?["items"], json!([]));
    Ok(())
}

#[test]
fn killed_and_stopped_runs_end_their_processes_and_can_continue() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"slow","title":"慢","kind":"command","run":["slow"]},
        {"id":"after","title":"之后","kind":"command","reads":["slow.log"],"run":["version"]},
    ]))?;
    let late = lab.path("late.txt");

    let mut child = lab.start_slow("1", "slow")?;
    lab.invoke(&START, 1)?;
    child.kill()?;
    child.wait()?;
    let runs = lab.invoke(&["list"], 0)?;
    assert_eq!(runs["runs"][0]["status"], "等待");
    assert_eq!(runs["runs"][0]["wait"], "中断");
    let recovered = lab.invoke(&["show", "1", "--events"], 0)?;
    let last = recovered["events"].as_array().unwrap().last().unwrap();
    assert_eq!(last["kind"], "step_end");
    assert_eq!(last["payload"]["status"], "中断");

    let mut child = lab.start_slow("2", "slow")?;
    lab.invoke(&["stop", "2"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    assert_eq!(lab.invoke(&["show", "2"], 0)?["run"]["status"], "已停止");
    write(&lab.path("release"), "")?;
    thread::sleep(Duration::from_secs(1));
    assert!(!late.exists(), "被结束的命令还在运行");

    for run in ["1", "2"] {
        let run = lab.invoke(&["resume", run], 0)?;
        assert_eq!(run["nodes"][0]["latest"]["attempt"], 2);
        assert_eq!(run["nodes"][1]["latest"]["attempt"], 1);
    }
    assert!(late.exists());
    Ok(())
}

#[test]
fn stopping_a_run_ends_the_command_its_worker_is_running() -> Result<()> {
    let mut node = supervised();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(json!([node]))?;
    lab.script([
        Reply::Call("dispatch", json!({"task": "慢慢做", "commands": ["slow"]})),
        Reply::Call("run_command", json!({"name": "slow"})),
    ]);
    let mut child = lab.start_slow("1", "工人 1 · run_command slow")?;
    let trace = lab.invoke(&["show", "1", "--events"], 0)?;
    assert!(
        trace["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "tool_start" && e["payload"]["worker"] == 1)
    );
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["status"], "已停止");
    write(&lab.path("release"), "")?;
    thread::sleep(Duration::from_secs(1));
    assert!(!lab.path("late.txt").exists(), "工人的命令还在运行");
    Ok(())
}

#[test]
fn missing_conditions_are_listed_together_and_nothing_starts() -> Result<()> {
    let mut work = implement();
    work["files"] = json!(["docs/rules.md"]);
    work["agent"] = json!({"executor":"pi","model":"anthropic/any","effort":"off"});
    let lab = Lab::new(json!([work]))?;
    let file = lab.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    workflow["requires"] = json!([
        {"name":"工具甲","run":["no-such-program"],"fix":"安装甲"},
        {"name":"设置乙","run":["git","config","pinode.missing"],"fix":"设置乙的值"},
        {"name":"有的","run":["git","--version"],"fix":"不该出现"},
    ]);
    write(&file, &workflow.to_string())?;
    for args in [&["check", "workflow", "--product", "product"][..], &START] {
        let error = lab.invoke(args, 1)?["error"].as_str().unwrap().to_owned();
        for expected in [
            "安装甲",
            "设置乙的值",
            "docs/rules.md",
            "pi auth login anthropic",
        ] {
            assert!(error.contains(expected), "缺少“{expected}”：\n{error}");
        }
        assert!(!error.contains("不该出现"));
    }
    assert_eq!(lab.invoke(&["list"], 0)?["runs"], json!([]));
    Ok(())
}

#[test]
fn gemini_uses_google_login_and_pi_tools_without_keys() -> Result<()> {
    let mut node = implement();
    node["agent"] = json!({"executor":"pi", "model":"google/gemini-test", "effort":"off"});
    let lab = Lab::new(json!([node]))?;
    let client = lab.path("google.mjs");
    write(
        &client,
        r#"
        import { readFileSync, existsSync } from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GEMINI_API_KEY","GOOGLE_API_KEY"]) {
          assert.equal(process.env[key], undefined);
        }
        if (args[0] === "--version") console.log("1.5.32");
        else if (args.join(" ") === "login --status") console.log("Signed in as fake (Google OAuth).");
        else {
          const flag = name => args[args.indexOf(name)+1];
          assert.equal(flag("--model"), "gemini-test");
          assert.equal(JSON.parse(flag("--settings")).useG1Credits, false);
          assert(!existsSync("greeting.txt"));
          const input = JSON.parse(readFileSync(0,"utf8")).message.content;
          assert(input.includes("greeting") || input.includes("换一句问候"));
          const done = input.includes('"role":"toolResult"');
          const action = done ? {tool:"deliver",arguments:JSON.stringify({summary:"ok",message:"hello"})}
                              : {tool:"read",arguments:JSON.stringify({path:"greeting.txt"})};
          console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:action,
            usage:{input_tokens:11,output_tokens:2,total_tokens:13}}}));
        }
    "#,
    )?;
    let output = lab
        .command(&START)
        .env("PINODE_AGY", &client)
        .env("ANTHROPIC_API_KEY", "test")
        .env("OPENAI_API_KEY", "test")
        .env("GOOGLE_API_KEY", "test")
        .env("GEMINI_API_KEY", "test")
        .output()?;
    ensure!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let shown = lab.invoke(&["show", "1", "implement", "--events"], 0)?;
    assert!(
        shown["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "tool_end" && e["payload"]["toolName"] == "read")
    );
    let step = &shown["steps"][0];
    assert_eq!(step["usage"]["input"], 22);
    assert_eq!(step["usage"]["output"], 4);
    assert!(
        step["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["text"] == "hello")
    );
    Ok(())
}

#[test]
fn google_requires_confirmed_oauth_even_when_a_key_exists() -> Result<()> {
    let mut node = implement();
    node["agent"] = json!({"executor":"pi","model":"gemini/gemini-test","effort":"off"});
    let lab = Lab::new(json!([node]))?;
    let client = lab.path("auth.mjs");
    write(
        &client,
        r#"
        if (process.argv[2] === "--version") console.log("1.5.32");
        else if (process.argv.slice(2).join(" ") === "login --status")
            console.log("Signed in as fake (API Key).");
        else process.exit(2);
    "#,
    )?;
    let status = lab
        .command_with(["--json", "auth"], &["status", "gemini"])
        .env("PINODE_AGY", &client)
        .output()?;
    assert!(status.status.success());
    let state: Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(state["providers"][0]["status"], "error");
    let run = lab
        .command(&START)
        .env("PINODE_AGY", &client)
        .env("GEMINI_API_KEY", "must-not-leak")
        .output()?;
    assert_eq!(run.status.code(), Some(1));
    let text = String::from_utf8(run.stdout)?;
    assert!(text.contains("Google OAuth") && !text.contains("must-not-leak"));
    assert_eq!(lab.invoke(&["list"], 0)?["runs"], json!([]));
    let missing = lab
        .command_with(["--json", "auth"], &["status", "gemini"])
        .env("PINODE_AGY", lab.path("missing.exe"))
        .output()?;
    let state: Value = serde_json::from_slice(&missing.stdout)?;
    assert_eq!(state["providers"][0]["status"], "missing_runtime");
    Ok(())
}

#[test]
fn m2_stream_is_visible_before_the_tool_finishes() -> Result<()> {
    let mut node = implement();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(json!([node]))?;
    lab.script([Reply::Stream, deliver()]);
    let mut child = lab.start_slow("1", "run_command slow")?;
    let live = lab.invoke(&["show", "--events", "1", "implement"], 0)?;
    write(&lab.path("release"), "")?;
    assert!(child.wait()?.success());
    let events = live["events"].as_array().context("events")?;
    assert_eq!(events.last().unwrap()["kind"], "tool_start", "{live}");
    assert_eq!(events.last().unwrap()["payload"]["args"]["name"], "slow");
    let deltas = |kind: &str| {
        events
            .iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| e["payload"]["delta"].as_str().unwrap())
            .collect::<String>()
    };
    assert_eq!(deltas("text_delta"), "开始检查", "{live}");
    assert_eq!(deltas("thinking_delta"), "检查需求", "{live}");
    assert!(!live.to_string().contains("OMIT_SIGNATURE"));
    let done = lab.invoke(&["show", "1", "--events"], 0)?;
    let all = done["events"].as_array().unwrap();
    assert_eq!(&all[..events.len()], events);
    assert_eq!(all[0]["kind"], "step_start");
    assert_eq!(all.last().unwrap()["kind"], "step_end");
    for (i, e) in all.iter().enumerate() {
        assert_eq!(e["seq"], i + 1);
    }
    assert!(all.iter().any(|e| e["kind"] == "tool_end"
        && e["payload"]["toolName"] == "deliver"
        && e["payload"]["result"]["details"]["summary"] == "改好了"));
    assert!(
        !lab.invoke(&["show", "1"], 0)?
            .as_object()
            .unwrap()
            .contains_key("events")
    );
    assert!(lab.text(&["show", "1", "--events"])?.contains("tool_end"));
    Ok(())
}

#[test]
fn m2_workflow_roundtrip_validates_before_replacing_files() -> Result<()> {
    let lab = Lab::new(
        json!([implement(),{"id":"check","title":"检查","kind":"command","reads":["implement.summary","implement.changes"],"run":["version"],"on_fail":{"goto":"implement","max":1}}]),
    )?;
    let mut view = lab.invoke(&["view", "workflow"], 0)?;
    assert_eq!(
        view["edges"],
        json!([{"from":"implement","to":"check","back":false},{"from":"check","to":"implement","back":true}])
    );
    view["bodies"]["implement"] = json!("新正文");
    let file = lab.path("view.json");
    write(&file, &view.to_string())?;
    lab.invoke(&["save", "view.json"], 0)?;
    assert_eq!(lab.invoke(&["view", "workflows/测试流程"], 0)?, view);
    let extra = lab.path("workflow/notes.txt");
    write(&extra, "保留")?;
    let save = ["save", "view.json", "--dir", "workflow"];
    lab.invoke(&save, 0)?;
    assert_eq!(lab.invoke(&["view", "workflow"], 0)?, view);
    let original = fs::read(lab.path("workflow/workflow.json"))?;
    view["bodies"]["implement"] = json!("不要保存");
    view["workflow"]["nodes"][0]["reads"] = json!(["check.log"]);
    write(&file, &view.to_string())?;
    assert!(
        lab.invoke(&save, 1)?["error"]
            .as_str()
            .unwrap()
            .contains("互相依赖")
    );
    assert_eq!(fs::read(lab.path("workflow/workflow.json"))?, original);
    assert_eq!(
        fs::read_to_string(lab.path("workflow/nodes/implement.md"))?,
        "新正文"
    );
    assert_eq!(fs::read_to_string(extra)?, "保留");
    view["workflow"]["nodes"][0]["reads"] = json!([]);
    view["workflow"]["name"] = json!("../escape");
    write(&file, &view.to_string())?;
    lab.invoke(&["save", "view.json"], 1)?;
    assert!(!lab.path("escape").exists());
    Ok(())
}

#[test]
fn m2_messages_are_persistent_and_scoped() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let scope = lab.path("scope.json");
    let architect = json!({"scope":"architect","project":"product"});
    let mut node =
        json!({"scope":"node","project":"product","workflow":"workflow","node_id":"implement"});
    let message = json!({"role":"assistant","content":"建议","proposal_json":{"body":"修改"}});
    write(&scope, &architect.to_string())?;
    write(&lab.path("message.json"), &message.to_string())?;
    let append = ["messages", "scope.json", "--append", "message.json"];
    let list = ["messages", "scope.json"];
    let saved = lab.invoke(&append, 0)?;
    assert_eq!(
        saved["messages"][0]["proposal_json"],
        message["proposal_json"]
    );
    write(&scope, &node.to_string())?;
    assert_eq!(lab.invoke(&list, 0)?["messages"], json!([]));
    lab.invoke(&append, 0)?;
    assert_eq!(
        lab.invoke(&append, 0)?["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    node["node_id"] = json!("other");
    write(&scope, &node.to_string())?;
    assert_eq!(lab.invoke(&list, 0)?["messages"], json!([]));
    write(&scope, &architect.to_string())?;
    assert_eq!(lab.invoke(&list, 0)?, saved);
    Ok(())
}

#[test]
fn m2_rerun_restores_code_and_reuses_prior_outputs() -> Result<()> {
    let mut edit = implement();
    edit["reads"] = json!(["plan.summary"]);
    let lab = Lab::new(json!([
        {"id":"plan","title":"方案","kind":"agent","gives":{"summary":"方案"},"writes":true},
        edit,
        {"id":"commit","title":"提交","kind":"command","reads":["implement.changes"],"run":["stage","commit"],"writes":true},
    ]))?;
    let definition = lab.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_slice(&fs::read(&definition)?)?;
    workflow["commands"]["stage"] = json!(["git", "add", "-A"]);
    workflow["commands"]["commit"] = json!([
        "git",
        "-c",
        "user.name=PiNode",
        "-c",
        "user.email=pinode@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        "test"
    ]);
    write(&definition, &workflow.to_string())?;
    let greeting = |text: &str| Reply::Call("write", json!({"path":"greeting.txt","content":text}));
    lab.script([
        greeting("planned\n"),
        Reply::Call("deliver", json!({"summary":"PLAN_V1"})),
        greeting("old\n"),
        deliver(),
    ]);
    let run = lab.start(0)?;
    let tree = lab.path("home/runs/1/product");
    let old = git(&tree, &["rev-parse", "HEAD"])?;
    let original = lab.invoke(&["show", "1", "implement"], 0)?;
    let input = &original["steps"][0]["inputs"][0];
    let path = Path::new(input["path"].as_str().unwrap());
    let rerun = ["rerun", "1", "implement"];
    let before = fs::read(path)?;
    write(path, "corrupt")?;
    assert!(
        lab.invoke(&rerun, 1)?["error"]
            .as_str()
            .unwrap()
            .contains("无法复用")
    );
    fs::write(path, before)?;
    let manual = tree.join("manual.txt");
    write(&manual, "keep")?;
    assert!(
        lab.invoke(&rerun, 1)?["error"]
            .as_str()
            .unwrap()
            .contains("额外改动")
    );
    assert_eq!(fs::read_to_string(&manual)?, "keep");
    fs::remove_file(&manual)?;
    lab.script([
        Reply::Call("read", json!({"path":"greeting.txt"})),
        greeting("new\n"),
        deliver(),
    ]);
    let again = lab.invoke(&rerun, 0)?;
    assert_eq!(again["nodes"][0]["latest"], run["nodes"][0]["latest"]);
    assert_eq!(again["nodes"][1]["latest"]["trigger"], "重跑");
    assert_eq!(again["nodes"][2]["latest"]["attempt"], 2);
    let history = lab.invoke(&["show", "1", "implement", "--events"], 0)?;
    assert_eq!(history["steps"][0]["superseded"], true);
    assert_eq!(history["steps"][1]["inputs"][0], *input);
    assert_eq!(
        history["steps"][1]["inputs"][0]["from_step"],
        run["nodes"][0]["latest"]["id"]
    );
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["step"] == history["steps"][1]["id"]
                && e["kind"] == "tool_end"
                && e["payload"]["toolName"] == "read"
                && e["payload"]["result"].to_string().contains("planned"))
    );
    assert_eq!(fs::read_to_string(tree.join("greeting.txt"))?.trim(), "new");
    assert_eq!(git(&tree, &["rev-parse", "HEAD^"])?, run["run"]["base"]);
    assert_eq!(
        git(&tree, &["rev-parse", "refs/pinode/run-1/3-after-head"])?,
        old
    );
    assert_eq!(git(&tree, &["status", "--porcelain"])?, "");
    assert_eq!(lab.requests.lock().unwrap().len(), 7);
    assert_eq!(
        fs::read_to_string(lab.path("product/greeting.txt"))?,
        "before\n"
    );
    Ok(())
}

#[test]
fn desktop_start_from_stdin_and_guarded_approval_use_frozen_definition() -> Result<()> {
    let lab = Lab::new(
        json!([implement(),{"id":"approve","title":"审批","kind":"human","reads":["implement.summary"]}]),
    )?;
    lab.script([deliver()]);
    let mut child = lab
        .command(&[
            "start",
            "workflow",
            "--product",
            "product",
            "--requirement",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all("需求来自桌面".as_bytes())?;
    let output = child.wait_with_output()?;
    assert_eq!(
        output.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let state: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(state["run"]["requirement"], "需求来自桌面");
    let stale = state["nodes"][0]["latest"]["id"].to_string();
    let rejected = lab.invoke(&["decide", "1", "pass", "--step", &stale], 1)?;
    assert!(rejected["error"].as_str().unwrap().contains("步骤已变化"));
    assert_eq!(lab.invoke(&["todo"], 0)?["items"][0]["node"], "approve");
    write(&lab.path("body.md"), "更新后的正文")?;
    for model in [
        "anthropic/claude-opus-5-5",
        "openai-codex/gpt-6.2-sol",
        "google/gemini-test",
    ] {
        let saved = lab.invoke(
            &[
                "edit",
                "workflow",
                "implement",
                "--body",
                "body.md",
                "--model",
                model,
            ],
            0,
        )?;
        assert_eq!(saved["workflow"]["nodes"][0]["agent"]["model"], model);
        assert_eq!(saved["bodies"]["implement"], "更新后的正文");
    }
    lab.invoke(
        &[
            "edit",
            "workflow",
            "implement",
            "--model",
            "unapproved/test",
        ],
        1,
    )?;
    let frozen = lab.invoke(&["view", "home/runs/1/workflow"], 0)?;
    assert_eq!(frozen["bodies"]["implement"], "按需求做");
    lab.invoke(&["save", "body.md"], 1)?;
    fs::create_dir_all(lab.path("workflows"))?;
    fs::rename(lab.path("workflow"), lab.path("workflows/demo"))?;
    let found = lab.invoke(&["workflows"], 0)?;
    assert_eq!(found["workflows"][0]["name"], "测试流程");
    Ok(())
}

#[test]
fn background_cli_keeps_running_without_a_desktop_handle() -> Result<()> {
    use pinode::flow::background::{Action, Job};
    let mut node = implement();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(
        json!([node,{"id":"approve","title":"验收","kind":"human","reads":["implement.summary"]}]),
    )?;
    lab.script([Reply::Stream, deliver()]);
    let spawn = |action| {
        let mut command = pinode::sys::command(env!("CARGO_BIN_EXE_pinode-cli"));
        command
            .current_dir(lab.root.path())
            .env("PI_CODING_AGENT_DIR", lab.path("profile"))
            .env("PINODE_FLOW_HOME", lab.path("home"));
        Job::spawn(command, &lab.path("product"), action)
    };
    let mut job = spawn(Action::Start(lab.path("workflow"), "后台运行".into()))?;
    let start = Instant::now();
    while !lab.path("home/runs/1/started").exists() {
        ensure!(
            !job.finished()? && start.elapsed() < Duration::from_secs(35),
            "后台 CLI 没有进入工具阶段"
        );
        thread::sleep(Duration::from_millis(80));
    }
    let db = pinode::flow::Flow::open_in(lab.path("home"))?;
    let steps = db.steps(1)?;
    assert_eq!(steps[0].activity, "run_command slow");
    let events = db.events(steps[0].id, 0)?;
    assert!(events.iter().any(|e| e.kind == "text_delta"));
    drop(job);
    write(&lab.path("release"), "")?;
    while db.run(1)?.status == pinode::flow::RunStatus::Running {
        ensure!(start.elapsed() < Duration::from_secs(45), "后台运行超时");
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.wait, Some(pinode::flow::Wait::Confirm));
    assert!(
        db.events(steps[0].id, events.last().unwrap().seq)?
            .iter()
            .any(|e| e.kind == "tool_end")
    );
    let approved = db.steps(1)?.last().unwrap().id;
    let mut job = spawn(Action::Decide {
        run: 1,
        step: approved,
        pass: true,
        note: "测试审批".into(),
    })?;
    while !job.finished()? {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.status, pinode::flow::RunStatus::Done);
    let mut replay = spawn(Action::Rerun(1, "approve".into()))?;
    while !replay.finished()? {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.wait, Some(pinode::flow::Wait::Confirm));
    assert_eq!(db.steps(1)?.last().unwrap().attempt, 2);
    Ok(())
}

impl Lab {
    fn project_flow(&self, args: &[&str], code: i32) -> Result<Value> {
        let mut command = self.command_with(["--project", "product"], &["--json", "flow"]);
        let output = command
            .args(args)
            .env("PINODE_AGY", self.path("agy.mjs"))
            .env("GEMINI_API_KEY", "must-not-reach-client")
            .env("ANTHROPIC_API_KEY", "must-not-reach-client")
            .env("OPENAI_API_KEY", "must-not-reach-client")
            .output()?;
        ensure!(
            output.status.code() == Some(code),
            "{args:?} → {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

#[test]
fn m4_architect_aligns_previews_and_creates_a_runnable_bundle() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let proposal = json!({"summary":"三步检查","workflow":{"format":1,"name":"demo",
        "commands":{"version":["git","--version"]},
        "nodes":[
            {"id":"one","title":"版本","kind":"command","run":["version"]},
            {"id":"two","title":"核对","kind":"command","run":["version"],"reads":["one.log"]},
            {"id":"three","title":"归档","kind":"command","run":["version"],"reads":["two.log"]}
        ]},"bodies":{"one":"查版本","two":"核对版本","three":"归档"}});
    lab.script([
        Reply::Call("read", json!({"path":"greeting.txt"})),
        Reply::Call(
            "write",
            json!({"path":"greeting.txt","content":"not allowed"}),
        ),
        Reply::Call("reply", json!({"text":"需要几步？"})),
        Reply::Call("propose_workflow", proposal.clone()),
        Reply::Call("propose_workflow", proposal),
    ]);
    let ask = |text| {
        lab.project_flow(
            &["architect", "--model", "local/scripted", "--message", text],
            0,
        )
    };
    let first = ask("建立检查流程")?;
    assert_eq!(first["content"], "需要几步？");
    assert!(first["proposal_json"].is_null());
    let draft = ask("三步")?;
    assert_eq!(
        fs::read_to_string(lab.path("product/greeting.txt"))?,
        "before\n"
    );
    assert_eq!(draft["preview"]["edges"].as_array().unwrap().len(), 2);
    assert_eq!(draft["preview"]["bodies"]["two"], "核对版本");
    assert!(!lab.path("product/workflows").exists());
    let id = draft["id"].to_string();
    lab.project_flow(&["apply", &id, "workflow"], 0)?;
    lab.project_flow(&["apply", &id, "workflow"], 1)?;
    assert_eq!(
        fs::read_to_string(lab.path("product/workflows/demo/nodes/one.md"))?,
        "查版本"
    );
    let duplicate = ask("再建同名流程")?;
    lab.project_flow(&["apply", &duplicate["id"].to_string(), "workflow"], 1)?;
    let done = lab.project_flow(
        &[
            "start",
            "product/workflows/demo",
            "--product",
            "product",
            "--requirement",
            "requirement.md",
        ],
        0,
    )?;
    assert_eq!(done["run"]["status"], "完成");
    assert_eq!(done["nodes"].as_array().unwrap().len(), 3);
    let requests = lab.requests.lock().unwrap();
    assert!(requests[0].to_string().contains("greeting.txt"));
    assert!(requests[1].to_string().contains("before"));
    assert!(requests[3].to_string().contains("需要几步？"));
    for request in requests.iter() {
        let names = tool_names(request);
        assert!(names.contains(&"propose_workflow") && names.contains(&"reply"));
        assert!(
            names
                .iter()
                .all(|n| matches!(*n, "ls" | "read" | "reply" | "propose_workflow"))
        );
    }
    Ok(())
}

#[test]
fn m4_node_chat_switches_to_oauth_and_replays_only_the_selected_run() -> Result<()> {
    let mut node = implement();
    node["reads"] = json!(["plan.log"]);
    let lab = Lab::new(json!([
        {"id":"plan","kind":"command","title":"方案","run":["version"]},
        node,{"id":"check","title":"检查","kind":"command","run":["version"],"reads":["implement.summary"]}
    ]))?;
    write(
        &lab.path("agy.mjs"),
        r#"
        import {readFileSync} from "node:fs";
        import assert from "node:assert/strict";
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GEMINI_API_KEY"]) assert.equal(process.env[key],undefined);
        const args=process.argv.slice(2);
        if(args[0]==="--version") console.log("1.5.32");
        else if(args[0]==="login") console.log("Signed in as fake (Google OAuth).");
        else {
            const content=JSON.parse(readFileSync(0,"utf8")).message.content;
            assert(content.includes("本次新说明"));
            assert(args.includes("gemini-offline"));
            const action={tool:"deliver",arguments:JSON.stringify({summary:"本次已完成",message:"模拟"})};
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:action}}));
        }
    "#,
    )?;
    lab.script([deliver(),Reply::Call("reply",json!({"text":"可修改实现节点"})),
        Reply::Call("propose_node",json!({"summary":"改用 Gemini","body":"本次新说明","model":"google/gemini-offline","writes":false})),
        Reply::Call("propose_node",json!({"summary":"改动源文件","body":"正式说明","model":"openai-codex/gpt-6.2-sol"})),
        Reply::Call("propose_node",json!({"summary":"忽略","body":"丢弃"}))
    ]);
    let initial = lab.start(0)?;
    let chat = |text| {
        lab.project_flow(
            &[
                "chat",
                "workflow",
                "implement",
                "--run",
                "1",
                "--model",
                "local/scripted",
                "--message",
                text,
            ],
            0,
        )
    };
    chat("分析本次实现")?;
    let draft = chat("切换模型后重跑")?;
    assert_eq!(draft["proposal_json"]["downstream"], json!(["check"]));
    let diff = draft["proposal_json"]["diff"].as_str().unwrap();
    for value in ["按需求做", "本次新说明", "google/gemini-offline", "writes"] {
        assert!(diff.contains(value), "{diff}");
    }
    let state = lab.project_flow(&["apply", &draft["id"].to_string(), "rerun"], 0)?;
    assert_eq!(
        state["nodes"][0]["latest"]["id"],
        initial["nodes"][0]["latest"]["id"]
    );
    assert_eq!(state["nodes"][1]["latest"]["attempt"], 2);
    assert_eq!(state["nodes"][2]["latest"]["attempt"], 2);
    assert_eq!(
        fs::read_to_string(lab.path("workflow/nodes/implement.md"))?,
        "按需求做"
    );
    assert_eq!(
        fs::read_to_string(lab.path("home/runs/1/workflow/nodes/implement.md"))?,
        "按需求做"
    );
    let active = pinode::flow::Flow::open_in(lab.path("home"))?.workflow(1)?;
    assert_eq!(active.bodies["implement"], "本次新说明");
    let source = |text| {
        lab.project_flow(
            &[
                "chat",
                "workflow",
                "implement",
                "--model",
                "local/scripted",
                "--message",
                text,
            ],
            0,
        )
    };
    let edit = source("改源定义")?;
    lab.project_flow(&["apply", &edit["id"].to_string(), "workflow"], 0)?;
    let view = lab.invoke(&["view", "workflow"], 0)?;
    assert_eq!(view["bodies"]["implement"], "正式说明");
    assert_eq!(view["workflow"]["nodes"][0]["agent"], Value::Null);
    assert_eq!(
        view["workflow"]["nodes"][1]["agent"]["model"],
        "openai-codex/gpt-6.2-sol"
    );
    let ignore = source("另一种方案")?;
    let id = ignore["id"].to_string();
    lab.project_flow(&["apply", &id, "ignore"], 0)?;
    lab.project_flow(&["apply", &id, "workflow"], 1)?;
    assert_eq!(lab.invoke(&["view", "workflow"], 0)?, view);
    let requests = lab.requests.lock().unwrap();
    let prompt = requests[2].to_string();
    for value in ["可修改实现节点", "git version", "改好了", "按需求做"] {
        assert!(prompt.contains(value), "缺少 {value}");
    }
    assert!(!tool_names(&requests[2]).contains(&"dispatch"));
    Ok(())
}

#[test]
fn m4_invalid_stale_and_unconfirmed_changes_cannot_modify_sources() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    lab.script([
        Reply::Call(
            "propose_node",
            json!({"summary":"错误连线","reads":["missing.text"]}),
        ),
        Reply::Call("propose_node", json!({"summary":"旧提案","body":"草稿一"})),
        Reply::Call("propose_node", json!({"summary":"新提案","body":"草稿二"})),
        Reply::Extra(
            "propose_node",
            json!({"summary":"额度不够","body":"禁止应用"}),
        ),
    ]);
    let ask = |code| {
        lab.project_flow(
            &[
                "chat",
                "workflow",
                "implement",
                "--model",
                "local/scripted",
                "--message",
                "修改说明",
            ],
            code,
        )
    };
    assert!(ask(1)?["error"].as_str().unwrap().contains("missing.text"));
    let old = ask(0)?;
    let current = ask(0)?;
    let apply =
        |message: &Value| lab.project_flow(&["apply", &message["id"].to_string(), "workflow"], 1);
    assert!(apply(&old)?["error"].as_str().unwrap().contains("替换"));
    let body = lab.path("workflow/nodes/implement.md");
    assert_eq!(fs::read_to_string(&body)?, "按需求做");
    write(&body, "外部修改")?;
    assert!(
        apply(&current)?["error"]
            .as_str()
            .unwrap()
            .contains("已变化")
    );
    assert!(ask(1)?["error"].as_str().unwrap().contains("额外用量"));
    assert_eq!(fs::read_to_string(&body)?, "外部修改");
    Ok(())
}

#[test]
fn m4_google_chat_runs_through_the_background_cli_without_paid_keys() -> Result<()> {
    use pinode::flow::{
        Conversation, Flow,
        background::{Action, Job},
    };
    let lab = Lab::new(json!([implement()]))?;
    let client = lab.path("agy.mjs");
    write(
        &client,
        r#"
        import {readFileSync} from "node:fs";
        import assert from "node:assert/strict";
        const args=process.argv.slice(2);
        for(const key of ["OPENAI_API_KEY","GEMINI_API_KEY","GOOGLE_API_KEY","ANTHROPIC_API_KEY"]) assert.equal(process.env[key],undefined);
        if(args[0]==="--version") console.log("1.5.32");
        else if(args[0]==="login") console.log("Signed in as fake (Google OAuth).");
        else {
            const schema=JSON.parse(args[args.indexOf("--json-schema")+1]);
            assert.deepEqual(schema.properties.tool.enum.sort(),["ls","propose_workflow","read","reply"]);
            assert.equal(JSON.parse(args[args.indexOf("--settings")+1]).useG1Credits,false);
            const input=JSON.parse(readFileSync(0,"utf8")).message.content;
            assert(input.includes("设计流程"));
            assert(!input.includes("Finish with deliver"));
            const action={tool:"reply",arguments:JSON.stringify({text:"请说明审批要求"})};
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:action}}));
        }
    "#,
    )?;
    let mut cmd = pinode::sys::command(env!("CARGO_BIN_EXE_pinode-cli"));
    cmd.current_dir(lab.root.path())
        .env("PINODE_FLOW_HOME", lab.path("home"))
        .env("PI_CODING_AGENT_DIR", lab.path("profile"))
        .env("PINODE_AGY", client)
        .env("ANTHROPIC_API_KEY", "blocked")
        .env("OPENAI_API_KEY", "blocked")
        .env("GOOGLE_API_KEY", "blocked")
        .env("GEMINI_API_KEY", "blocked");
    let project = lab.path("product");
    let scope = Conversation::Architect {
        project: project.clone(),
        workflow: None,
    };
    let mut job = Job::spawn(
        cmd,
        &project,
        Action::Chat {
            scope: scope.clone(),
            model: "google/gemini-offline".into(),
            text: "设计流程".into(),
        },
    )?;
    let start = Instant::now();
    while !job.finished()? {
        ensure!(start.elapsed() < Duration::from_secs(40), "对话未完成");
        thread::sleep(Duration::from_millis(80));
    }
    let db = Flow::open_in(lab.path("home"))?;
    let history = db.messages(&scope)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].message.content, "请说明审批要求");
    assert!(db.runs()?.is_empty());
    Ok(())
}
