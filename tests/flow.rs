//! Runs workflows through the command line with the real Pi. The model is a
//! scripted server on this machine, so nothing here needs a login or network.

use anyhow::{Context, Result, bail, ensure};
use weft::sys::git;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

mod each_item;
mod parallel;
mod real_cli;
mod run_commit;
mod run_edit;
mod session_resume;
mod triggers;

/// What the model does when asked next.
enum Reply {
    Call(&'static str, Value),
    /// The same, paid for with extra usage.
    Extra(&'static str, Value),
    Stream,
    Refuse,
    /// No answer for a long while.
    Hang,
    /// An HTTP error: status line and body.
    Status(&'static str, Value),
}

struct Lab {
    root: TempDir,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Value>>>,
    /// Request line and credential of everything that reached the server.
    heads: Arc<Mutex<Vec<(String, String)>>>,
}

const MARKER: &str = "OUTSIDE_RULE_MARKER";

impl Lab {
    fn new(nodes: Value) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let replies: Arc<Mutex<VecDeque<Reply>>> = Arc::default();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let heads: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let port = serve(replies.clone(), requests.clone(), heads.clone())?;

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
                "user.name=Weft",
                "-c",
                "user.email=weft@localhost",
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
            heads,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// A proposal made from the workflow as it now stands.
    fn proposal(&self, edit: impl FnOnce(&mut Value), bodies: Value) -> Result<Value> {
        let text = fs::read_to_string(self.path("workflow/workflow.json"))?;
        let mut workflow: Value = serde_json::from_str(&text)?;
        edit(&mut workflow);
        Ok(json!({"summary":"改动","workflow":workflow,"bodies":bodies}))
    }

    fn script(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_with(["--json", "flow"], args)
    }

    fn command_with(&self, front: [&str; 2], args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_weft-cli"));
        cmd.args(front)
            .args(args)
            .current_dir(self.root.path())
            .env("WEFT_FLOW_HOME", self.path("home"))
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
fn serve(
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Value>>>,
    heads: Arc<Mutex<Vec<(String, String)>>>,
) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let (replies, requests, heads) = (replies.clone(), requests.clone(), heads.clone());
            // A client may open a connection ahead and leave it silent.
            thread::spawn(move || answer(stream, &replies, &requests, &heads));
        }
    });
    Ok(port)
}

fn answer(
    stream: TcpStream,
    replies: &Mutex<VecDeque<Reply>>,
    requests: &Mutex<Vec<Value>>,
    heads: &Mutex<Vec<(String, String)>>,
) {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    let mut line = String::new();
    let (mut request_line, mut credential) = (String::new(), String::new());
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        let lower = line.to_ascii_lowercase();
        if request_line.is_empty() {
            request_line = line.trim_end().to_owned();
        } else if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        } else if lower.starts_with("authorization:") || lower.starts_with("x-api-key:") {
            credential.push_str(line.trim_end());
        }
        line.clear();
    }
    if request_line.is_empty() {
        return;
    }
    heads.lock().unwrap().push((request_line, credential));
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    requests
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or_default());
    let error = |status: &str, body: &str| {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nx-should-retry: false\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let reply = replies.lock().unwrap().pop_front();
    let response = match reply {
        Some(Reply::Call(tool, input)) => stream_call(tool, input, "", false),
        Some(Reply::Stream) => stream_call("run_command", json!({"name":"slow"}), "", true),
        Some(Reply::Extra(tool, input)) => stream_call(
            tool,
            input,
            "anthropic-ratelimit-unified-overage-in-use: true\r\n",
            false,
        ),
        Some(Reply::Status(status, body)) => error(status, &body.to_string()),
        Some(Reply::Hang) => return thread::sleep(Duration::from_secs(60)),
        Some(Reply::Refuse) | None => error(
            "400 Bad Request",
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"scripted refusal"}}"#,
        ),
    };
    let _ = reader.get_mut().write_all(response.as_bytes());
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
    event_stream(headers, &events)
}

fn event_stream(headers: &str, events: &[Value]) -> String {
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
        &["rev-list", "--count", "HEAD..weft/run-1"],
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

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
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
fn a_command_that_could_not_test_waits_without_going_back() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"check","title":"检查","kind":"command","run":["probe"],
         "on_fail":{"goto":"check","max":1}},
    ]))?;
    // The command exits with whatever the file in the lab says.
    lab.redefine(|w| {
        w["commands"]["probe"] = json!(["node", "-e",
            "process.exit(Number(require('fs').readFileSync('../../../../code.txt','utf8')))"]);
    })?;
    write(&lab.path("code.txt"), "75")?;
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "中断");
    assert_eq!(run["nodes"][0]["latest"]["status"], "中断");
    assert_eq!(run["nodes"][0]["latest"]["reason"], "probe 没测成（退出码 75）");
    assert_eq!(run["nodes"][0]["latest"]["attempt"], 1);
    assert_eq!(run["nodes"][0]["loops"], json!({"used": 0, "allowed": 1}));

    write(&lab.path("code.txt"), "0")?;
    let run = lab.invoke(&["resume", "1"], 0)?;
    assert_eq!(run["nodes"][0]["latest"]["status"], "通过");
    assert_eq!(run["nodes"][0]["latest"]["attempt"], 2);
    assert_eq!(run["nodes"][0]["loops"], json!({"used": 0, "allowed": 1}));

    // Any other exit code still goes back.
    write(&lab.path("code.txt"), "1")?;
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "回边用完");
    assert_eq!(run["nodes"][0]["loops"], json!({"used": 1, "allowed": 1}));
    Ok(())
}

#[test]
fn a_step_may_finish_the_run_early_with_its_conclusion() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"decide","title":"决定","kind":"agent","reads":["run.requirement"],
         "gives":{"decision":{"choices":["做","搁置","不做"],"about":"做不做"},"why":"理由"},
         "pass":{"decision":"做"},"end":{"when":"decision","is":["搁置","不做"],"reason":"why"}},
        {"id":"next","title":"后续","kind":"command","reads":["decide.decision"],"run":["version"]},
    ]))?;
    let decide = |choice: &str| {
        Reply::Call("deliver", json!({"decision": choice, "why": "没有用户需要它"}))
    };
    let ending = json!({"conclusion":"不做","reason":"没有用户需要它"});

    lab.script([decide("不做")]);
    let run = lab.start(0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert_eq!(run["run"]["ending"], ending);
    assert_eq!(run["nodes"][0]["latest"]["status"], "通过");
    assert_eq!(run["nodes"][0]["latest"]["ending"], ending);
    assert!(run["nodes"][1]["latest"].is_null());
    assert_eq!(lab.invoke(&["list"], 0)?["runs"][0]["ending"], ending);
    assert!(lab.text(&["list"])?.contains("#1 不做 · "));
    let shown = lab.text(&["show", "1"])?;
    assert!(shown.contains("结论 不做 · 没有用户需要它"), "{shown}");
    assert_eq!(lab.invoke(&["todo"], 0)?["items"], json!([]));
    lab.invoke(&["resume", "1"], 1)?;

    // Doing the step again takes the conclusion back.
    lab.script([decide("做")]);
    let run = lab.invoke(&["rerun", "1", "decide"], 0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert!(run["run"]["ending"].is_null());
    assert_eq!(run["nodes"][1]["latest"]["status"], "通过");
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
fn stopping_a_run_ends_the_command_its_agent_is_running() -> Result<()> {
    let mut node = implement();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(json!([node]))?;
    lab.script([Reply::Call("run_command", json!({"name": "slow"}))]);
    let mut child = lab.start_slow("1", "运行 slow")?;
    let trace = lab.invoke(&["show", "1", "--events"], 0)?;
    assert!(
        trace["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "tool_start" && e["payload"]["toolName"] == "run_command")
    );
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["status"], "已停止");
    write(&lab.path("release"), "")?;
    thread::sleep(Duration::from_secs(1));
    assert!(!lab.path("late.txt").exists(), "agent 运行的命令还在运行");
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
        {"name":"设置乙","run":["git","config","weft.missing"],"fix":"设置乙的值"},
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
        .env("WEFT_AGY", &client)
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
fn gpt_models_merge_visible_codex_ids_without_changing_the_oauth_route() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let home = lab.path("codex");
    fs::create_dir_all(&home)?;
    write(
        &home.join("models_cache.json"),
        r#"{"models":[
        {"slug":"gpt-6.3-astra","visibility":"list","base_url":"ignored"},
        {"slug":"gpt-hidden","visibility":"hide"},
        {"slug":"other/model","visibility":"list"},
        {"slug":"gpt-invalid:high","visibility":"list"}
    ]}"#,
    )?;
    write(
        &home.join("models_cache.codex_work_desktop.json"),
        r#"{"models":[
        {"slug":"gpt-6.3-astra","visibility":"list"},
        {"slug":"gpt-new","visibility":"list"}
    ]}"#,
    )?;
    let result = lab
        .command_with(["--json", "auth"], &["models", "gpt"])
        .env("CODEX_HOME", &home)
        .env("OPENAI_API_KEY", "blocked")
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let response: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(response["prefix"], "openai-codex");
    let ids = response["models"].as_array().unwrap();
    assert_eq!(ids[0], "gpt-6.3-astra");
    assert_eq!(ids[1], "gpt-new");
    assert_eq!(ids.iter().filter(|id| **id == "gpt-6.3-astra").count(), 1);
    for bad in ["gpt-hidden", "other/model", "gpt-invalid:high"] {
        assert!(!ids.contains(&json!(bad)));
    }
    Ok(())
}

#[test]
fn claude_models_follow_the_cli_and_fall_back_when_it_hangs_or_fails() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let client = lab.path("claude-models.mjs");
    let pid_file = lab.path("claude-models.pid");
    write(
        &client,
        &format!(
            r#"
        import assert from "node:assert/strict";
        import {{ writeFileSync }} from "node:fs";
        import {{ createInterface }} from "node:readline";
        for (const key of ["ANTHROPIC_API_KEY","ANTHROPIC_BASE_URL","CLAUDE_CODE_SIMPLE"]) {{
            assert.equal(process.env[key], undefined);
        }}
        switch (process.env.TEST_MODELS) {{
            case "fail": process.exit(1);
            case "hang":
                writeFileSync({pid_file:?}, String(process.pid));
                setInterval(() => {{}}, 1000);
                break;
            default: createInterface({{ input: process.stdin }}).on("line", line => {{
                const request = JSON.parse(line);
                assert.equal(request.request.subtype, "initialize");
                const models = ["claude-opus-5-5", "claude-opus-5-5", "claude-fable-5-2",
                    "claude-sonnet-4-6", "claude-haiku-4-5-20251001", "claude-sonnet-5-5",
                    "claude-opus-4-6"].map(id => ({{ value: id, resolvedModel: id }}));
                console.log(JSON.stringify({{ type: "control_response", response: {{
                    subtype: "success", request_id: request.request_id, response: {{ models }} }} }}));
            }});
        }}
    "#
        ),
    )?;
    let list = |mode: &str| -> Result<Vec<String>> {
        let out = lab
            .command_with(["--json", "auth"], &["models", "claude"])
            .env("WEFT_CLAUDE", &client)
            .env("TEST_MODELS", mode)
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
            .env("CLAUDE_CODE_SIMPLE", "1")
            .output()?;
        ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let response: Value = serde_json::from_slice(&out.stdout)?;
        Ok(serde_json::from_value(response["models"].clone())?)
    };
    assert_eq!(
        list("answer")?,
        [
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-haiku-4-5-20251001",
        ]
    );
    for mode in ["fail", "hang"] {
        let ids = list(mode)?;
        assert_eq!(ids[..2], ["claude-opus-5-6", "claude-sonnet-5-6"], "{mode}");
        for id in ["claude-opus-4-6", "claude-sonnet-4-6"] {
            assert!(ids.iter().any(|i| i == id), "{mode} {ids:?}");
        }
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{mode} {ids:?}");
    }
    // The CLI that never answered is gone.
    let pid = fs::read_to_string(&pid_file)?;
    let alive = Command::new("node")
        .args(["-e", &format!("process.kill({pid}, 0)")])
        .output()?;
    assert!(!alive.status.success(), "模型查询进程 {pid} 仍在运行");
    Ok(())
}

#[test]
fn gemini_model_choices_require_oauth_and_filter_the_cli_output() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let client = lab.path("models.mjs");
    write(
        &client,
        r#"
        import assert from "node:assert/strict";
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GOOGLE_API_KEY","GEMINI_API_KEY"]) {
            assert.equal(process.env[key], undefined);
        }
        switch (process.argv.slice(2).join(" ")) {
            case "--version": console.log("1.6.0"); break;
            case "login --status": console.log(process.env.TEST_LOGIN); break;
            case "models": console.log("Fetching models...\ngemini-one\tFirst\nother-model\ngemini-one\ngemini-two Second\ngemini-bad/key"); break;
            default: process.exit(2);
        }
    "#,
    )?;
    let list = |login: &str| {
        lab.command_with(["--json", "auth"], &["models", "gemini"])
            .env("WEFT_AGY", &client)
            .env("TEST_LOGIN", login)
            .env("OPENAI_API_KEY", "blocked")
            .env("GEMINI_API_KEY", "blocked")
            .env("GOOGLE_API_KEY", "blocked")
            .output()
    };
    let result = list("Signed in as fake (Google OAuth).")?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let response: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(response["models"], json!(["gemini-one", "gemini-two"]));
    assert_eq!(response["prefix"], "google");
    assert_eq!(list("unknown")?.status.code(), Some(1));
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
        .env("WEFT_AGY", &client)
        .output()?;
    assert!(status.status.success());
    let state: Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(state["providers"][0]["status"], "error");
    let run = lab
        .command(&START)
        .env("WEFT_AGY", &client)
        .env("GEMINI_API_KEY", "must-not-leak")
        .output()?;
    assert_eq!(run.status.code(), Some(1));
    let text = String::from_utf8(run.stdout)?;
    assert!(text.contains("Google OAuth") && !text.contains("must-not-leak"));
    assert_eq!(lab.invoke(&["list"], 0)?["runs"], json!([]));
    let missing = lab
        .command_with(["--json", "auth"], &["status", "gemini"])
        .env("WEFT_AGY", lab.path("missing.exe"))
        .output()?;
    let state: Value = serde_json::from_slice(&missing.stdout)?;
    assert_eq!(state["providers"][0]["status"], "missing_runtime");
    Ok(())
}

#[test]
fn stream_is_visible_before_the_tool_finishes() -> Result<()> {
    let mut node = implement();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(json!([node]))?;
    lab.script([Reply::Stream, deliver()]);
    let mut child = lab.start_slow("1", "运行 slow")?;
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
fn workflow_roundtrip_validates_before_replacing_files() -> Result<()> {
    let lab = Lab::new(
        json!([implement(),{"id":"check","title":"检查","kind":"command","reads":["implement.summary","implement.changes"],"run":["version"],"on_fail":{"goto":"implement","max":1}}]),
    )?;
    let mut view = lab.invoke(&["view", "workflow"], 0)?;
    assert_eq!(
        view["edges"],
        json!([
            {"from":"implement","to":"check","back":false,"items":["summary","changes"]},
            {"from":"check","to":"implement","back":true,"items":[]}
        ])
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
fn messages_are_persistent_and_scoped() -> Result<()> {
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
fn rerun_restores_code_and_reuses_prior_outputs() -> Result<()> {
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
        "user.name=Weft",
        "-c",
        "user.email=weft@localhost",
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
        git(&tree, &["rev-parse", "refs/weft/run-1/3-after-head"])?,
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
    use weft::flow::background::{Action, Job};
    let mut node = implement();
    node["commands"] = json!(["slow"]);
    let lab = Lab::new(
        json!([node,{"id":"approve","title":"验收","kind":"human","reads":["implement.summary"]}]),
    )?;
    lab.script([Reply::Stream, deliver()]);
    let spawn = |action| {
        let mut command = weft::sys::command(env!("CARGO_BIN_EXE_weft-cli"));
        command
            .current_dir(lab.root.path())
            .env("PI_CODING_AGENT_DIR", lab.path("profile"))
            .env("WEFT_FLOW_HOME", lab.path("home"));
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
    let db = weft::flow::Flow::open_in(lab.path("home"))?;
    let steps = db.steps(1)?;
    assert_eq!(steps[0].activity, "运行 slow");
    let events = db.events(steps[0].id, 0)?;
    assert!(events.iter().any(|e| e.kind == "text_delta"));
    drop(job);
    write(&lab.path("release"), "")?;
    while db.run(1)?.status == weft::flow::RunStatus::Running {
        ensure!(start.elapsed() < Duration::from_secs(45), "后台运行超时");
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.wait, Some(weft::flow::Wait::Confirm));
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
        constraints: String::new(),
    })?;
    while !job.finished()? {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.status, weft::flow::RunStatus::Done);
    let mut replay = spawn(Action::Rerun(1, "approve".into()))?;
    while !replay.finished()? {
        thread::sleep(Duration::from_millis(80));
    }
    assert_eq!(db.run(1)?.wait, Some(weft::flow::Wait::Confirm));
    assert_eq!(db.steps(1)?.last().unwrap().attempt, 2);
    Ok(())
}

impl Lab {
    fn project_flow(&self, args: &[&str], code: i32) -> Result<Value> {
        let mut command = self.command_with(["--project", "product"], &["--json", "flow"]);
        let output = command
            .args(args)
            .env("WEFT_AGY", self.path("agy.mjs"))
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
fn architect_aligns_previews_and_creates_a_runnable_bundle() -> Result<()> {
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
        // A second workflow of that name is turned down, twice.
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
    assert!(duplicate["proposal_json"].is_null());
    assert!(duplicate["content"].as_str().unwrap().contains("同名工作流"));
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
fn node_chat_switches_to_oauth_and_replays_only_the_selected_run() -> Result<()> {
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
    let agent = |model: &str| json!({"executor":"pi","model":model,"effort":"medium"});
    lab.script([deliver(),Reply::Call("reply",json!({"text":"可修改实现节点"})),
        Reply::Call("propose_workflow", lab.proposal(|w| {
            w["nodes"][1]["agent"] = agent("google/gemini-offline");
            w["nodes"][1]["writes"] = json!(false);
        }, json!({"implement":"本次新说明"}))?),
        Reply::Call("propose_workflow", lab.proposal(
            |w| w["nodes"][1]["agent"] = agent("openai-codex/gpt-6.2-sol"),
            json!({"implement":"正式说明"}))?),
        Reply::Call("propose_workflow", lab.proposal(|_| {}, json!({"implement":"丢弃"}))?),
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
    let changes = draft["proposal_json"]["changes"].to_string();
    for value in ["「实现」", "google/gemini-offline", "不再改代码", "改了说明正文"] {
        assert!(changes.contains(value), "{changes}");
    }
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
    let active = weft::flow::Flow::open_in(lab.path("home"))?.workflow(1)?;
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
    for value in ["可修改实现节点", "git", "改好了", "按需求做"] {
        assert!(prompt.contains(value), "缺少 {value}");
    }
    assert!(
        tool_names(&requests[2])
            .iter()
            .all(|n| matches!(*n, "ls" | "read" | "reply" | "propose_workflow"))
    );
    Ok(())
}

#[test]
fn the_main_chat_edits_the_open_workflow_and_keeps_what_it_did_not_touch() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","run":["version"],"reads":["implement.summary"],
            "on_fail":{"goto":"implement","max":2,"send":["check.log"]}},
        {"id":"extra","title":"归档","kind":"command","run":["version"],"reads":["check.log"]}
    ]))?;
    // Body text that a model retyping it would not get back exactly.
    let kept = "按需求做  \r\n\r\n- 尾部空格  \r\n";
    write(&lab.path("workflow/nodes/implement.md"), kept)?;
    let added = lab.proposal(
        |w| {
            w["nodes"][1]["on_fail"]["max"] = json!(3);
            w["nodes"][0]["id"] = json!("research");
            w["nodes"][0]["title"] = json!("调研");
            w["nodes"][1]["reads"] = json!(["research.summary"]);
            w["nodes"][1]["on_fail"]["goto"] = json!("research");
            w["nodes"][2] = json!({"id":"confirm","title":"人工确认","kind":"human","reads":["check.log"]});
        },
        json!({"confirm":"看一眼结果"}),
    )?;
    let mut added = added;
    added["renames"] = json!({"implement":"research"});
    let mut fresh = lab.proposal(|w| w["name"] = json!("周报"), json!({}))?;
    fresh["target"] = json!("new");
    fresh["bodies"] = json!({"implement":"写周报","check":"检查","extra":"归档"});
    lab.script([
        Reply::Call("propose_workflow", added.clone()),
        Reply::Call("propose_workflow", added),
        Reply::Call("propose_workflow", fresh),
    ]);
    let ask = |text| {
        lab.project_flow(
            &[
                "architect",
                "--workflow",
                "workflow",
                "--model",
                "local/scripted",
                "--message",
                text,
            ],
            0,
        )
    };
    lab.invoke(&["node", "move", "workflow", "implement", "40", "50"], 0)?;
    let node_chat = lab.project_flow(&["conversation", "new", "workflow", "implement"], 0)?;

    let draft = ask("验收不过最多打回 3 次")?;
    assert!(lab.requests.lock().unwrap()[0].to_string().contains("尾部空格"));
    let changes: Vec<&str> = draft["proposal_json"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for line in [
        "「调研」的内部名称 implement → research",
        "「实现」改名为「调研」",
        "「检查」：最多打回 2 次 → 3 次",
        "新增人工确认步骤「人工确认」（在「检查」之后）",
        "删除步骤「归档」",
    ] {
        assert!(changes.contains(&line), "缺少 {line} {changes:?}");
    }
    // A file changed since the proposal was made refuses it.
    write(&lab.path("workflow/nodes/check.md"), "别处改的")?;
    let refused = lab.project_flow(&["apply", &draft["id"].to_string(), "workflow"], 1)?;
    assert!(refused["error"].as_str().unwrap().contains("已变化"), "{refused}");

    let draft = ask("再提一次")?;
    let applied = lab.project_flow(&["apply", &draft["id"].to_string(), "workflow"], 0)?;
    assert_eq!(applied["renames"], json!({"implement":"research"}));
    lab.invoke(&["check", "workflow"], 0)?;
    let read = |name: &str| fs::read_to_string(lab.path(name));
    assert_eq!(read("workflow/nodes/research.md")?, kept);
    assert_eq!(read("workflow/nodes/check.md")?, "别处改的");
    assert!(!lab.path("workflow/nodes/implement.md").exists());
    assert!(!lab.path("workflow/nodes/extra.md").exists());
    let view = lab.invoke(&["view", "workflow"], 0)?;
    assert_eq!(view["layout"]["research"], json!([40, 50]));
    let moved = lab.project_flow(&["conversations"], 0)?;
    let moved = moved["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == node_chat["id"])
        .context("节点对话")?;
    assert_eq!(moved["node_id"], "research");

    let new = ask("帮我做一个写周报的流程")?;
    assert_eq!(new["proposal_json"]["changes"][0], "新建工作流「周报」");
    lab.project_flow(&["apply", &new["id"].to_string(), "workflow"], 0)?;
    assert_eq!(read("product/workflows/周报/nodes/implement.md")?, "写周报");
    Ok(())
}

#[test]
fn invalid_stale_and_unconfirmed_changes_cannot_modify_sources() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let broken = lab.proposal(
        |w| w["nodes"][0]["reads"] = json!(["missing.text"]),
        json!({}),
    )?;
    let draft = |body| lab.proposal(|_| {}, json!({"implement": body}));
    lab.script([
        // Refused, sent back once, refused again.
        Reply::Call("propose_workflow", broken.clone()),
        Reply::Call("propose_workflow", broken.clone()),
        // Refused, then put right.
        Reply::Call("propose_workflow", broken),
        Reply::Call("propose_workflow", draft("草稿一")?),
        Reply::Call("propose_workflow", draft("草稿二")?),
        Reply::Extra("propose_workflow", draft("禁止应用")?),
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
    let refused = ask(0)?;
    assert!(refused["proposal_json"].is_null());
    let said = refused["content"].as_str().unwrap();
    assert!(
        said.contains("原定义没有动") && said.contains("「实现」这一步") && said.contains("missing.text"),
        "{said}"
    );
    let old = ask(0)?;
    assert_eq!(old["proposal_json"]["status"], "pending");
    {
        let requests = lab.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        // Only a retry's message carries what was turned down.
        let turned_down = r#"\"rejected\":"#;
        assert!(!requests[0].to_string().contains(turned_down));
        for retry in [&requests[1], &requests[3]] {
            let retry = retry.to_string();
            assert!(retry.contains(turned_down) && retry.contains("missing.text"));
        }
    }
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
fn conversations_are_managed_apart_and_old_commands_continue_the_latest() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let reply = |text: &str| Reply::Call("reply", json!({ "text": text }));
    lab.script([
        reply("一"),
        reply("二"),
        reply("三"),
        Reply::Call("propose_workflow", lab.proposal(|_| {}, json!({"implement":"新说明"}))?),
    ]);
    let run = |args: &[&str]| lab.project_flow(args, 0);
    let list = || -> Result<Vec<Value>> {
        Ok(run(&["conversations"])?["conversations"]
            .as_array()
            .context("conversations")?
            .clone())
    };

    let first = run(&["architect", "--model", "local/scripted", "--message", "甲\n第二行"])?;
    let one = first["conversation"].to_string();
    // The saved model carries the old command on.
    assert_eq!(run(&["architect", "--message", "乙"])?["conversation"], first["conversation"]);
    assert_eq!(list()?[0]["title"], "甲");
    assert_eq!(list()?[0]["model"], "local/scripted");
    assert_eq!(list()?[0]["effort"], "");

    let second = run(&["conversation", "new", "--title", "另一个"])?;
    let two = second["id"].to_string();
    assert_eq!(list()?[0]["id"], second["id"]);
    let missing = lab.project_flow(&["architect", "--message", "丙"], 1)?;
    assert!(missing["error"].as_str().unwrap().contains("缺少 --model"));
    let sent = run(&["conversation", "send", &two, "--model", "local/scripted", "--effort", "high", "--message", "丙"])?;
    assert_eq!(sent["content"], "三");
    assert_eq!(run(&["messages", "--conversation", &one])?["messages"].as_array().unwrap().len(), 4);
    assert_eq!(run(&["messages", "--conversation", &two])?["messages"].as_array().unwrap().len(), 2);
    assert_eq!(list()?[0]["effort"], "high");
    assert_eq!(run(&["conversation", "rename", &two, "新名字"])?["title"], "新名字");

    // A node conversation is bound to its node, and a proposal dies with it.
    let node = run(&["conversation", "new", "workflow", "implement"])?;
    assert_eq!(node["scope"], "node");
    lab.project_flow(&["conversation", "new", "workflow", "missing"], 1)?;
    lab.project_flow(&["conversation", "new", "workflow", "implement", "--run", "7"], 1)?;
    let node_id = node["id"].to_string();
    let draft = run(&["conversation", "send", &node_id, "--model", "local/scripted", "--message", "改"])?;
    run(&["conversation", "delete", &node_id])?;
    let gone = lab.project_flow(&["apply", &draft["id"].to_string(), "workflow"], 1)?;
    assert!(gone["error"].as_str().unwrap().contains("已删除"), "{gone}");
    lab.project_flow(&["messages", "--conversation", &node_id], 1)?;
    lab.project_flow(&["conversation", "send", &node_id, "--message", "问"], 1)?;
    lab.project_flow(&["conversation", "delete", &node_id], 1)?;
    assert_eq!(fs::read_to_string(lab.path("workflow/nodes/implement.md"))?, "按需求做");
    assert_eq!(list()?.len(), 2);
    let text = lab.text(&["conversations", "--all"])?;
    assert!(text.contains("新名字") && text.contains("建图"), "{text}");
    Ok(())
}

#[test]
fn conversations_reply_side_by_side_and_each_takes_one_turn() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    // Holds every reply until the test releases it.
    write(
        &lab.path("agy.mjs"),
        r#"
        import {existsSync, readFileSync, writeFileSync} from "node:fs";
        const args=process.argv.slice(2);
        if(args[0]==="--version") console.log("1.5.32");
        else if(args[0]==="login") console.log("Signed in as fake (Google OAuth).");
        else if(args[0]!=="conversations") {
            const input=JSON.parse(readFileSync(0,"utf8")).message.content;
            const who=input.includes("问题甲") ? "a" : "b";
            writeFileSync(new URL(`./asked-${who}`, import.meta.url), "");
            while(!existsSync(new URL("./release", import.meta.url))) await new Promise(r=>setTimeout(r,30));
            const reply={action:"reply",text:`回答${who}`,proposal_json:""};
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:reply}}));
        }
    "#,
    )?;
    let db = weft::flow::Flow::open_in(lab.path("home"))?;
    let scope = weft::flow::Scope::Architect {
        project: lab.path("product"),
    };
    let new = || db.create_conversation(&scope, "", None, None, None);
    let (a, b) = (new()?.id, new()?.id);
    let send = |id: i64, text: &str| -> Result<Child> {
        Ok(lab
            .command_with(["--project", "product"], &["--json", "flow"])
            .args(["conversation", "send", &id.to_string()])
            .args(["--model", "google/gemini-offline", "--message", text])
            .env("WEFT_AGY", lab.path("agy.mjs"))
            .stdout(Stdio::piped())
            .spawn()?)
    };
    let first = send(a, "问题甲")?;
    let second = send(b, "问题乙")?;
    let start = Instant::now();
    while !(lab.path("asked-a").exists() && lab.path("asked-b").exists()) {
        ensure!(start.elapsed() < Duration::from_secs(40), "两个对话没有同时进行");
        thread::sleep(Duration::from_millis(30));
    }
    assert!(db.conversations(None)?.iter().all(|c| c.busy));
    let refused = send(a, "插话")?.wait_with_output()?;
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stdout).contains("正在回复"));
    assert!(db.delete_conversation(a).is_err());
    write(&lab.path("release"), "")?;
    for child in [first, second] {
        assert!(child.wait_with_output()?.status.success());
    }
    for (id, answer) in [(a, "回答a"), (b, "回答b")] {
        let messages = db.messages(id)?;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].message.content, answer);
        assert!(!db.conversation(id)?.busy);
    }
    Ok(())
}

#[test]
fn google_chat_runs_through_the_background_cli_without_paid_keys() -> Result<()> {
    use weft::flow::{
        Flow, Scope,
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
            assert.deepEqual(schema.properties.action.enum.slice().sort(),["propose_workflow","reply"]);
            const settings=JSON.parse(args[args.indexOf("--settings")+1]);
            assert.equal(settings.useG1Credits,false);
            assert.equal(settings.permissions,undefined);
            assert(args.includes("--dangerously-skip-permissions") && !args.includes("--sandbox"));
            const input=JSON.parse(readFileSync(0,"utf8")).message.content;
            assert(input.includes("设计流程"));
            const reply={action:"reply",text:"请说明审批要求",proposal_json:""};
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:reply}}));
        }
    "#,
    )?;
    let mut cmd = weft::sys::command(env!("CARGO_BIN_EXE_weft-cli"));
    cmd.current_dir(lab.root.path())
        .env("WEFT_FLOW_HOME", lab.path("home"))
        .env("PI_CODING_AGENT_DIR", lab.path("profile"))
        .env("WEFT_AGY", client)
        .env("ANTHROPIC_API_KEY", "blocked")
        .env("OPENAI_API_KEY", "blocked")
        .env("GOOGLE_API_KEY", "blocked")
        .env("GEMINI_API_KEY", "blocked");
    let project = lab.path("product");
    let scope = Scope::Architect {
        project: project.clone(),
    };
    let conversation = Flow::open_in(lab.path("home"))?.latest_or_create(&scope)?;
    let mut job = Job::spawn(
        cmd,
        &project,
        Action::Chat {
            conversation,
            model: Some("google/gemini-offline".into()),
            effort: Some("medium".into()),
            service_tier: None,
            workflow: None,
            text: "设计流程".into(),
        },
    )?;
    let start = Instant::now();
    while !job.finished()? {
        ensure!(start.elapsed() < Duration::from_secs(40), "对话未完成");
        thread::sleep(Duration::from_millis(80));
    }
    let db = Flow::open_in(lab.path("home"))?;
    let history = db.messages(conversation)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].message.content, "请说明审批要求");
    assert!(db.runs()?.is_empty());
    Ok(())
}

#[test]
fn approval_constraints_reach_implement_and_review_while_notes_stay_informational() -> Result<()> {
    let mut work = implement();
    work["reads"] = json!(["run.requirement", "plan.text", "approve.constraints"]);
    let lab = Lab::new(json!([
        {"id":"plan","title":"方案","kind":"agent","reads":["run.requirement"],"gives":{"text":"方案"}},
        {"id":"approve","title":"确认","kind":"human","reads":["plan.text"],
         "on_fail":{"goto":"plan","max":2,"send":["plan.text","approve.comment"]}},
        work,
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["has-hello"],
         "on_fail":{"goto":"implement","max":1,"send":["check.log"]}},
        {"id":"review","title":"验收","kind":"agent",
         "reads":["run.requirement","plan.text","approve.constraints","implement.changes","check.log"],
         "gives":{
             "verdict":{"choices":["pass","fail"],"about":"是否通过"},
             "report":"验收报告"
         },
         "pass":{"verdict":"pass"},
         "on_fail":{"goto":"implement","max":2,"send":["review.report"]}}
    ]))?;
    let plan = |text: &str| Reply::Call("deliver", json!({"text": text}));
    let greet = |text: &str| {
        [
            Reply::Call("write", json!({"path": "greeting.txt", "content": text})),
            deliver(),
        ]
    };
    let verdict = |v: &str, report: &str| Reply::Call("deliver", json!({"verdict": v, "report": report}));
    let asked = |index: usize| lab.requests.lock().unwrap()[index].to_string();

    // Run #1: approval passes with a binding constraint AND an informational note.
    lab.script([plan("实现打招呼")]);
    assert_eq!(lab.start(3)?["run"]["wait"], "确认");

    // Rejecting with --constraints must be denied to keep constraints pass-only.
    lab.invoke(
        &[
            "decide",
            "1",
            "reject",
            "--note",
            "重做",
            "--constraints",
            "不能带约束打回",
        ],
        1,
    )?;

    // Attempt 1 misses the constraint -> review fails -> attempt 2 fixes it -> review passes.
    lab.script(greet("hello\n"));
    lab.script([verdict("fail", "未满足约束：缺少旧参数行为")]);
    lab.script(greet("hello --legacy\n"));
    lab.script([verdict("pass", "已核对旧参数行为")]);
    let run1 = lab.invoke(
        &[
            "decide",
            "1",
            "pass",
            "--constraints",
            "保留旧参数行为",
            "--note",
            "以后优化文案",
        ],
        0,
    )?;
    assert_eq!(run1["run"]["status"], "完成");

    // Both implement (req 1, 4) and review (req 3, 6) receive constraints, NOT the informational note.
    for index in [1, 3, 4, 6] {
        let prompt = asked(index);
        assert!(prompt.contains("保留旧参数行为"), "req {index} missing constraint");
        assert!(prompt.contains("approve#1"), "req {index} missing source attempt");
        assert!(!prompt.contains("以后优化文案"), "req {index} leaked informational note");
    }

    // Verify show output carries exact source attempts and distinct fingerprints across retries.
    let review_show = lab.invoke(&["show", "1", "review"], 0)?;
    let steps = review_show["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    fn changes_fp(step: &Value) -> &Value {
        step["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == "implement.changes")
            .unwrap()
    }
    let c1 = changes_fp(&steps[0]);
    let c2 = changes_fp(&steps[1]);
    assert_eq!(c1["from"], "implement#1");
    assert_eq!(c2["from"], "implement#2");
    assert_ne!(c1["fingerprint"], c2["fingerprint"]);
    assert_eq!(c1["fingerprint"].as_str().unwrap().len(), 40);

    // Informational note is still preserved on the approve step's comment output.
    let approve_show = lab.invoke(&["show", "1", "approve"], 0)?;
    let approve_outputs = approve_show["steps"][0]["outputs"].as_array().unwrap();
    assert!(
        approve_outputs
            .iter()
            .any(|o| o["name"] == "comment" && o["text"] == "以后优化文案")
    );
    assert!(
        approve_outputs
            .iter()
            .any(|o| o["name"] == "constraints" && o["text"] == "保留旧参数行为")
    );

    // Run #2: approval passes with ONLY an informational note and no binding constraints.
    let before_run2 = lab.requests.lock().unwrap().len();
    lab.script([plan("第二轮方案")]);
    assert_eq!(lab.start(3)?["run"]["wait"], "确认");
    lab.script(greet("hello\n"));
    lab.script([verdict("pass", "无额外约束，按方案通过")]);
    let run2 = lab.invoke(&["decide", "2", "pass", "--note", "以后优化文案"], 0)?;
    assert_eq!(run2["run"]["status"], "完成");
    for offset in [1, 3] {
        let prompt = asked(before_run2 + offset);
        assert!(prompt.contains("本次确认未追加额外约束"));
        assert!(!prompt.contains("以后优化文案"));
    }
    Ok(())
}

#[test]
fn isolated_trial_compares_review_methods_without_touching_original_run() -> Result<()> {
    let mut work = implement();
    work["reads"] = json!(["run.requirement"]);
    let lab = Lab::new(json!([
        work,
        {"id":"review","title":"验收","kind":"agent",
         "reads":["run.requirement","implement.changes"],
         "commands":["version","commit"],
         "gives":{
             "verdict":{"choices":["pass","fail"],"about":"是否通过"},
             "report":"验收报告"
         },
         "pass":{"verdict":"pass"}}
    ]))?;
    // Add a side-effect command named "commit" to workflow.json to verify trial blocks it.
    let manifest_path = lab.path("workflow/workflow.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    manifest["commands"]["commit"] = json!(["git", "commit", "-m", "should-be-blocked"]);
    write(&manifest_path, &serde_json::to_string_pretty(&manifest)?)?;
    write(&lab.path("workflow/nodes/review.md"), "旧版验收方法")?;
    // Put another workflow control file into product HEAD so we can verify trial blocks reading it.
    write(
        &lab.path("product/workflows/demo/nodes/secret.md"),
        "CANARY_SECRET_NODE_PROMPT\n",
    )?;
    git(&lab.path("product"), &["add", "-A"])?;
    git(
        &lab.path("product"),
        &[
            "-c",
            "user.name=Weft",
            "-c",
            "user.email=weft@localhost",
            "commit",
            "-m",
            "add workflow file",
        ],
    )?;

    let greet = [
        Reply::Call("write", json!({"path": "greeting.txt", "content": "hello\n"})),
        deliver(),
    ];
    lab.script(greet);
    lab.script([Reply::Call(
        "deliver",
        json!({"verdict": "fail", "report": "旧版验收误判未通过"}),
    )]);
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "不通过");

    // Snapshot original run state before preview & trials.
    let before_show = lab.invoke(&["show", "1"], 0)?;
    let before_head = git(&lab.path("home/runs/1/product"), &["rev-parse", "HEAD"])?;
    let requests_before_preview = lab.requests.lock().unwrap().len();

    // Preview returns all three isolated layers without calling any model.
    let preview = lab.invoke(&["preview", "workflow", "review", "--run", "1"], 0)?;
    assert!(preview["system"].as_str().unwrap().contains("验收"));
    assert!(preview["role"].as_str().unwrap().contains("旧版验收方法"));
    assert!(preview["bindings"].as_str().unwrap().contains("implement.changes"));
    assert_eq!(lab.requests.lock().unwrap().len(), requests_before_preview);

    // Export reproducible case directory from run #1 review step.
    let case_dir = lab.path("cases/review-1");
    let exported = lab.invoke(
        &["export-case", "1", "review", "--out", case_dir.to_str().unwrap()],
        0,
    )?;
    assert_eq!(exported["case"]["source"]["run"], 1);
    assert_eq!(exported["case"]["source"]["node"], "review");
    assert!(case_dir.join("case.json").is_file());
    assert!(case_dir.join("body.md").is_file());
    assert!(case_dir.join("product/greeting.txt").is_file());

    // Trial A: replace body with improved instructions, also try reading another node prompt and writing.
    let v2_body = lab.path("review-v2.md");
    write(&v2_body, "新版独立验收方法：严格依据差异与证据判断。")?;
    let req_before_trial = lab.requests.lock().unwrap().len();
    lab.script([
        Reply::Call("read", json!({"path": "workflows/demo/nodes/secret.md"})),
        Reply::Call("write", json!({"path": "tamper.txt", "content": "nope"})),
        Reply::Call(
            "deliver",
            json!({"verdict": "pass", "report": "新版方法核对通过"}),
        ),
    ]);
    let trial = lab.invoke(
        &[
            "try",
            "--case",
            case_dir.to_str().unwrap(),
            "--body",
            v2_body.to_str().unwrap(),
        ],
        0,
    )?;
    assert_eq!(trial["changed"], json!(["body"]));
    assert_eq!(trial["blocked_commands"], json!(["commit"]));
    assert_eq!(trial["baseline"]["passed"], false);
    assert_eq!(trial["trial"]["passed"], true);
    assert_eq!(trial["comparison"]["same_verdict"], false);
    assert_eq!(trial["trial"]["outputs"]["verdict"], "pass");
    let denied = trial["trial"]["denied"].as_array().unwrap();
    assert!(
        denied
            .iter()
            .any(|d| d.as_str().unwrap_or_default().contains("隔离限制")),
        "expected workflow control read to be denied: {denied:?}"
    );
    assert!(
        denied
            .iter()
            .any(|d| d.as_str().unwrap_or_default().contains("未授权的工具 write")),
        "expected write tool to be denied in trial: {denied:?}"
    );
    // Verify v2 body reached the trial prompt and original case body was untouched.
    let trial_prompt = lab.requests.lock().unwrap()[req_before_trial].to_string();
    assert!(trial_prompt.contains("新版独立验收方法"));
    assert!(!trial_prompt.contains("CANARY_SECRET_NODE_PROMPT"));
    assert_ne!(fs::read_to_string(case_dir.join("body.md"))?, fs::read_to_string(&v2_body)?);

    // Trial B: runtime error is reported with failure_layer = "runtime" without mutating run #1.
    lab.script([Reply::Refuse]);
    let failed_trial = lab.invoke(&["try", "--case", case_dir.to_str().unwrap()], 0)?;
    assert_eq!(failed_trial["trial"]["status"], "中断");
    assert_eq!(failed_trial["trial"]["failure_layer"], "runtime");

    // Original run state, worktree HEAD and steps must be completely unchanged.
    assert_eq!(lab.invoke(&["show", "1"], 0)?, before_show);
    assert_eq!(
        git(&lab.path("home/runs/1/product"), &["rev-parse", "HEAD"])?,
        before_head
    );

    // Trial C: tampering with an input file breaks fingerprint validation before execution.
    let first_input = case_dir.join(
        exported["case"]["inputs"][0]["file"]
            .as_str()
            .unwrap(),
    );
    write(&first_input, "tampered input content")?;
    let tampered = lab.invoke(&["try", "--case", case_dir.to_str().unwrap()], 1)?;
    assert!(tampered["error"].as_str().unwrap().contains("指纹不匹配"));
    Ok(())
}

#[test]
fn readonly_node_isolation_blocks_other_node_prompts_and_canary_markers() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"review","title":"独立验收","kind":"agent",
         "reads":["run.requirement"],
         "gives":{"verdict":{"choices":["pass","fail"],"about":"结论"},"report":"报告"},
         "pass":{"verdict":"pass"}}
    ]))?;
    write(
        &lab.path("product/workflows/other/nodes/implement.md"),
        "CANARY_OTHER_NODE_PROMPT_991\n",
    )?;
    git(&lab.path("product"), &["add", "-A"])?;
    git(
        &lab.path("product"),
        &[
            "-c",
            "user.name=Weft",
            "-c",
            "user.email=weft@localhost",
            "commit",
            "-m",
            "add canary node prompt",
        ],
    )?;

    // Store a canary marker in chat history to confirm it never enters execution.
    let db = weft::flow::Flow::open_in(lab.path("home"))?;
    let scope = weft::flow::Scope::Architect {
        project: lab.path("product"),
    };
    db.append_message(
        db.latest_or_create(&scope)?,
        &weft::flow::Message {
            role: weft::flow::Speaker::User,
            content: "CANARY_CHAT_HISTORY_772".into(),
            proposal_json: None,
        },
    )?;

    lab.script([
        Reply::Call("read", json!({"path": "workflows/other/nodes/implement.md"})),
        Reply::Call("deliver", json!({"verdict": "pass", "report": "仅凭合法材料完成"})),
    ]);
    let run = lab.start(0)?;
    assert_eq!(run["run"]["status"], "完成");

    let reqs = lab.requests.lock().unwrap();
    for req in reqs.iter() {
        let s = req.to_string();
        assert!(!s.contains("CANARY_OTHER_NODE_PROMPT_991"));
        assert!(!s.contains("CANARY_CHAT_HISTORY_772"));
    }
    let show = lab.invoke(&["show", "1", "review"], 0)?;
    let denied = show["steps"][0]["denied"].as_array().unwrap();
    assert!(
        denied
            .iter()
            .any(|d| d.as_str().unwrap_or_default().contains("隔离限制")),
        "expected read of other node prompt to be blocked and logged: {denied:?}"
    );
    Ok(())
}

#[test]
fn shared_roles_support_cross_workflow_reuse_independent_upgrades_and_missing_slot_checks() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"plan","title":"方案","kind":"agent","reads":["run.requirement"],"gives":{"plan":"方案"}}
    ]))?;
    // Seed project guidelines file in product repo.
    write(&lab.path("product/GUIDE.md"), "PROJECT_GUIDE_V1: keep tests green\n")?;
    git(&lab.path("product"), &["add", "-A"])?;
    git(
        &lab.path("product"),
        &[
            "-c",
            "user.name=Weft",
            "-c",
            "user.email=weft@localhost",
            "commit",
            "-m",
            "add guide",
        ],
    )?;

    // Create shared role independent-review@1.0.0 under product/roles/.
    let role_v1 = json!({
        "format": 1,
        "id": "independent-review",
        "version": "1.0.0",
        "title": "独立验收",
        "maintainer": "qa-team",
        "summary": "共享验收角色",
        "inputs": {
            "requirement": {"about": "需求", "required": true},
            "criteria": {"about": "验收依据", "required": true},
            "constraints": {"about": "可选约束", "required": false},
            "diff": {"about": "代码差异", "required": true},
            "test_log": {"about": "测试日志", "required": true}
        },
        "knowledge": {
            "guidelines": {"about": "项目规范", "required": true}
        },
        "gives": {
            "verdict": {"choices": ["pass", "fail"], "about": "是否通过"},
            "report": "验收报告"
        },
        "pass": {"verdict": "pass"},
        "writes": false,
        "commands": []
    });
    let role_dir = lab.path("product/roles/independent-review");
    write(&role_dir.join("role.json"), &serde_json::to_string_pretty(&role_v1)?)?;
    write(&role_dir.join("role.md"), "REVIEW_V1_0_METHOD：依据槽位核对。")?;

    // Helper to create a workflow in product/workflows/<name> using the shared role.
    let make_flow = |dir_name: &str, name: &str, role_ref: &str, criteria_node: &str, criteria_out: &str| -> Result<PathBuf> {
        let dir = lab.path(&format!("product/workflows/{dir_name}"));
        let manifest = json!({
            "format": 1,
            "name": name,
            "agent": {"executor": "pi", "model": "local/fake", "effort": "off"},
            "commands": {"has-hello": ["powershell", "-NoProfile", "-Command", "exit 0"]},
            "nodes": [
                {"id": criteria_node, "title": "依据", "kind": "agent", "reads": ["run.requirement"],
                 "gives": {criteria_out: "依据正文"}},
                {"id": "implement", "title": "实现", "kind": "agent",
                 "reads": ["run.requirement", format!("{criteria_node}.{criteria_out}")],
                 "writes": true, "gives": {"summary": "自评"}},
                {"id": "check", "title": "检查", "kind": "command", "reads": ["implement.changes"], "run": ["has-hello"]},
                {"id": "review", "title": "验收", "kind": "agent",
                 "role": role_ref,
                 "bind": {
                     "requirement": "run.requirement",
                     "criteria": format!("{criteria_node}.{criteria_out}"),
                     "diff": "implement.changes",
                     "test_log": "check.log"
                 },
                 "knowledge": {"guidelines": "GUIDE.md"}}
            ]
        });
        write(&dir.join("workflow.json"), &serde_json::to_string_pretty(&manifest)?)?;
        write(&dir.join(format!("nodes/{criteria_node}.md")), "产出依据")?;
        write(&dir.join("nodes/implement.md"), "实现任务")?;
        write(&dir.join("nodes/check.md"), "运行检查")?;
        Ok(dir)
    };

    let flow_a = make_flow("flow-a", "开发流程", "independent-review@1.0.0", "plan", "plan")?;
    let flow_b = make_flow("flow-b", "版本核对", "independent-review@1.0.0", "spec", "criteria")?;

    // flow roles discovers the shared role and cross-references both workflows.
    let roles_out = lab.project_flow(&["roles"], 0)?;
    let roles = roles_out["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0]["id"], "independent-review");
    assert_eq!(roles[0]["used_by"].as_array().unwrap().len(), 2);

    // Editing a shared role's body from a single workflow must be rejected.
    let bad_body = lab.path("try-overwrite.md");
    write(&bad_body, "试图覆盖公共角色")?;
    let denied_edit = lab.project_flow(
        &["edit", flow_a.to_str().unwrap(), "review", "--body", bad_body.to_str().unwrap()],
        1,
    )?;
    assert!(denied_edit["error"].as_str().unwrap().contains("共享角色"));

    // Missing required slot (drop test_log, leaving only self-report) fails check immediately.
    let broken_dir = lab.path("product/workflows/broken");
    let broken_manifest = json!({
        "format": 1,
        "name": "缺少日志",
        "agent": {"executor": "pi", "model": "local/fake", "effort": "off"},
        "nodes": [
            {"id": "plan", "title": "方案", "kind": "agent", "reads": ["run.requirement"], "gives": {"plan": "方案"}},
            {"id": "implement", "title": "实现", "kind": "agent", "reads": ["plan.plan"], "writes": true, "gives": {"summary": "自评全部通过"}},
            {"id": "review", "title": "验收", "kind": "agent",
             "role": "independent-review@1.0.0",
             "bind": {"requirement": "run.requirement", "criteria": "plan.plan", "diff": "implement.changes"},
             "knowledge": {"guidelines": "GUIDE.md"}}
        ]
    });
    write(&broken_dir.join("workflow.json"), &serde_json::to_string_pretty(&broken_manifest)?)?;
    write(&broken_dir.join("nodes/plan.md"), "方案")?;
    write(&broken_dir.join("nodes/implement.md"), "实现")?;
    let broken_check = lab.project_flow(&["check", broken_dir.to_str().unwrap()], 1)?;
    assert!(broken_check["error"].as_str().unwrap().contains("缺少必填输入绑定：test_log"));

    // Archive 1.0.0 and publish 1.1.0; upgrade ONLY flow-a to 1.1.0.
    write(
        &role_dir.join("versions/1.0.0/role.json"),
        &serde_json::to_string_pretty(&role_v1)?,
    )?;
    write(&role_dir.join("versions/1.0.0/role.md"), "REVIEW_V1_0_METHOD：依据槽位核对。")?;
    let mut role_v2 = role_v1.clone();
    role_v2["version"] = json!("1.1.0");
    write(&role_dir.join("role.json"), &serde_json::to_string_pretty(&role_v2)?)?;
    write(&role_dir.join("role.md"), "REVIEW_V1_1_METHOD：新版严格核对。")?;

    let mut manifest_a: Value = serde_json::from_slice(&fs::read(flow_a.join("workflow.json"))?)?;
    manifest_a["nodes"][3]["role"] = json!("independent-review@1.1.0");
    write(&flow_a.join("workflow.json"), &serde_json::to_string_pretty(&manifest_a)?)?;

    // Run flow-a (upgraded to 1.1.0) and flow-b (pinned at 1.0.0).
    let req_file = lab.path("requirement.md");
    let run_a_before = lab.requests.lock().unwrap().len();
    lab.script([
        Reply::Call("deliver", json!({"plan": "计划A"})),
        Reply::Call("write", json!({"path": "greeting.txt", "content": "hello\n"})),
        Reply::Call("deliver", json!({"summary": "改好了"})),
        Reply::Call("deliver", json!({"verdict": "pass", "report": "1.1.0 通过"})),
    ]);
    let out_a = lab.project_flow(
        &["start", flow_a.to_str().unwrap(), "--product", lab.path("product").to_str().unwrap(), "--requirement", req_file.to_str().unwrap()],
        0,
    )?;
    assert_eq!(out_a["run"]["status"], "完成");
    let review_req_a = lab.requests.lock().unwrap().last().unwrap().to_string();
    assert!(review_req_a.contains("REVIEW_V1_1_METHOD"));
    assert!(review_req_a.contains("PROJECT_GUIDE_V1"));
    assert!(review_req_a.contains("guidelines"));
    assert!(review_req_a.contains("criteria"));
    assert!(lab.requests.lock().unwrap().len() > run_a_before);

    lab.script([
        Reply::Call("deliver", json!({"criteria": "核对清单B"})),
        Reply::Call("write", json!({"path": "greeting.txt", "content": "hello b\n"})),
        Reply::Call("deliver", json!({"summary": "改好了B"})),
        Reply::Call("deliver", json!({"verdict": "pass", "report": "1.0.0 通过"})),
    ]);
    let out_b = lab.project_flow(
        &["start", flow_b.to_str().unwrap(), "--product", lab.path("product").to_str().unwrap(), "--requirement", req_file.to_str().unwrap()],
        0,
    )?;
    assert_eq!(out_b["run"]["status"], "完成");
    let review_req_b = lab.requests.lock().unwrap().last().unwrap().to_string();
    assert!(review_req_b.contains("REVIEW_V1_0_METHOD"));
    assert!(!review_req_b.contains("REVIEW_V1_1_METHOD"));

    // Extract an embedded node from flow-a into a brand new shared role.
    let extracted = lab.project_flow(
        &["extract-role", flow_a.to_str().unwrap(), "implement", "--as", "code-implementer"],
        0,
    )?;
    assert_eq!(extracted["role"]["id"], "code-implementer");
    assert!(lab.path("product/roles/code-implementer/role.json").is_file());
    assert!(lab.path("product/roles/code-implementer/role.md").is_file());
    Ok(())
}

#[test]
fn official_clis_start_with_full_access_and_deliver_via_schema() -> Result<()> {
    let nodes = json!([
        {
            "id": "plan",
            "title": "方案",
            "kind": "agent",
            "reads": ["run.requirement"],
            "commands": ["version"],
            "timeout_minutes": 7,
            "gives": {"plan": "方案正文"},
            "agent": {"executor": "claude", "model": "anthropic/claude-haiku-5-5", "effort": "high"}
        },
        {
            "id": "implement",
            "title": "实现",
            "kind": "agent",
            "reads": ["run.requirement", "plan.plan"],
            "writes": true,
            "gives": {"summary": "改动说明"},
            "agent": {"executor": "codex", "model": "openai-codex/gpt-6.2-sol", "effort": "xhigh"}
        },
        {
            "id": "review",
            "title": "验收",
            "kind": "agent",
            "reads": ["run.requirement", "plan.plan", "implement.changes"],
            "gives": {
                "verdict": {"choices": ["pass", "fail"], "about": "结论"},
                "report": "验收报告"
            },
            "pass": {"verdict": "pass"},
            "writes": true,
            "commands": ["version"],
            "agent": {"executor": "agy", "model": "google/gemini-mock", "effort": "low"}
        }
    ]);
    let lab = Lab::new(nodes)?;
    let cleanup_log = lab.path("agy-cleaned.txt");

    let mock_claude = lab.path("mock-claude.mjs");
    write(
        &mock_claude,
        r#"
        import { readFileSync } from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GEMINI_API_KEY","GOOGLE_API_KEY"]) {
            assert.equal(process.env[key], undefined, `key ${key} must be stripped`);
        }
        if (args[0] === "auth" && args[1] === "status") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        assert(args.includes("--print"));
        // Kept, so that a step that is cut off can go on in it.
        assert(!args.includes("--no-session-persistence") && !args.includes("--resume"));
        assert(args.includes("--dangerously-skip-permissions"));
        for (const limit of ["--restricted", "--safe-mode", "--tools", "--allowedTools", "--disallowedTools",
                "--strict-mcp-config", "--disable-slash-commands", "--mcp-config", "--add-dir", "--permission-mode"]) {
            assert(!args.includes(limit), limit);
        }
        const settings = JSON.parse(readFileSync(args[args.indexOf("--settings") + 1], "utf8"));
        assert.equal(settings.permissions, undefined);
        // The user's and the product's settings cannot move off the subscription.
        assert.equal(settings.apiKeyHelper, "");
        for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_OAUTH_TOKEN"]) {
            assert.equal(settings.env[key], "", key);
        }
        // Commands keep the CLI's own time limits.
        assert(!Object.keys(settings.env).some((key) => key.includes("TIMEOUT")));
        assert(args[args.indexOf("--system-prompt") + 1].includes("后台"));
        assert.equal(process.env.CLAUDE_CODE_DISABLE_CLAUDE_MDS, "1");
        const system = args[args.indexOf("--system-prompt") + 1];
        assert(system.includes("完整权限") && system.includes('version：["git","--version"]'), system);
        assert(system.includes("TodoWrite"), system);
        assert.equal(process.env.CLAUDE_CODE_ENABLE_TODO_TOOLS, "1");
        assert.equal(process.env.CLAUDE_CODE_ENABLE_TASKS, "0");
        assert(!args.includes("--bare"), "must never pass --bare under OAuth");
        assert.equal(args[args.indexOf("--effort") + 1], "high");
        const prompt = readFileSync(0, "utf8");
        assert(prompt.includes("换一句问候"));
        console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
        console.log(JSON.stringify({type:"stream_event",event:{delta:{type:"thinking_delta",thinking:"分析需求"}}}));
        const todo = (id, states, parent) => console.log(JSON.stringify({type:"assistant",parent_tool_use_id:parent,
            message:{content:[{type:"tool_use",id,name:"TodoWrite",input:{todos:states.map((status,i)=>
                ({content:["读现状","写方案","列风险"][i],status,activeForm:"-"}))}}]}}));
        console.log(JSON.stringify({type:"assistant",message:{content:[{type:"tool_use",id:"q1",name:"ToolSearch",input:{query:"select:TodoWrite"}}]}}));
        todo("w1", ["in_progress","pending","pending"], null);
        todo("w2", ["completed","in_progress","pending"], null);
        // A subagent's own list is not the step's.
        todo("w3", ["completed","completed","completed"], "toolu_agent");
        console.log(JSON.stringify({type:"assistant",message:{content:[{type:"tool_use",id:"t1",name:"Read",input:{file_path:"greeting.txt"}}]}}));
        console.log(JSON.stringify({type:"user",message:{content:[{type:"tool_result",tool_use_id:"t1",is_error:false,content:"hello"}]}}));
        console.log(JSON.stringify({type:"stream_event",event:{delta:{type:"text_delta",text:"完成方案"}}}));
        console.log(JSON.stringify({
            type:"result",is_error:false,stop_reason:"end_turn",total_cost_usd:0.01,
            usage:{input_tokens:100,output_tokens:25,cache_read_input_tokens:40,cache_creation_input_tokens:10},
            structured_output:{plan:"CLAUDE_PLAN_OK"}
        }));
    "#,
    )?;

    let mock_codex = lab.path("mock-codex.mjs");
    write(
        &mock_codex,
        r#"
        import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GEMINI_API_KEY","GOOGLE_API_KEY"]) {
            assert.equal(process.env[key], undefined, `key ${key} must be stripped`);
        }
        if (args[0] === "login" && args[1] === "status") {
            console.log("Logged in using ChatGPT");
            process.exit(0);
        }
        assert.equal(args[0], "exec");
        assert(!args.includes("--ephemeral") && !args.includes("resume"));
        assert(args.includes("--dangerously-bypass-approvals-and-sandbox"));
        for (const limit of ["-s", "--sandbox", "--disable", "--ignore-user-config", "--ignore-rules"]) {
            assert(!args.includes(limit), limit);
        }
        for (const key of ["web_search", "model_catalog_json", "mcp_servers", "windows.sandbox", "sandbox_"]) {
            assert(!args.some((arg) => arg.startsWith(key)), key);
        }
        // The user's config applies, but not to where the model is billed.
        for (const pinned of ['model_provider="openai"', 'forced_login_method="chatgpt"',
                'openai_base_url="https://chatgpt.com/backend-api/codex"',
                'chatgpt_base_url="https://chatgpt.com/backend-api/"']) {
            assert.equal(args[args.indexOf(pinned) - 1], "-c", pinned);
        }
        assert(args.includes("project_doc_max_bytes=0"));
        assert(!args.some((arg) => arg.startsWith("background_terminal")));
        assert(args.includes('model_reasoning_effort="xhigh"'));
        const prompt = readFileSync(0, "utf8");
        assert(prompt.includes("CLAUDE_PLAN_OK"));
        assert(prompt.includes("update_plan"));
        assert(args.includes("tools.update_plan.enabled=true"));
        writeFileSync(".gitignore", ".scene/\nnode_modules/\n");
        mkdirSync(".scene");
        writeFileSync(".scene/shot.png", "png");
        mkdirSync("node_modules");
        writeFileSync("node_modules/dependency.js", "");
        const todo = (type, done) => console.log(JSON.stringify({type,item:{id:"l1",type:"todo_list",
            items:["改问候","加测试","写说明"].map((text,i)=>({text,completed:i<done}))}}));
        todo("item.started", 0);
        todo("item.updated", 1);
        writeFileSync("greeting.txt", "hello from codex\n");
        const outFile = args[args.indexOf("-o") + 1];
        writeFileSync(outFile, JSON.stringify({summary:"CODEX_IMPL_OK"}));
        console.log(JSON.stringify({type:"thread.started",thread_id:"t-codex"}));
        console.log(JSON.stringify({type:"item.started",item:{id:"c1",type:"command_execution",command:"edit greeting.txt"}}));
        console.log(JSON.stringify({type:"item.completed",item:{id:"c1",type:"command_execution",exit_code:0,status:"completed",aggregated_output:"ok"}}));
        console.log(JSON.stringify({type:"item.completed",item:{id:"m1",type:"agent_message",text:"{\"summary\":\"CODEX_IMPL_OK\"}"}}));
        console.log(JSON.stringify({type:"turn.completed",usage:{input_tokens:200,cached_input_tokens:80,output_tokens:50}}));
    "#,
    )?;

    let mock_agy = lab.path("mock-agy.mjs");
    write(
        &mock_agy,
        &format!(
            r#"
        import {{ readFileSync, appendFileSync, writeFileSync }} from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        for (const key of ["ANTHROPIC_API_KEY","OPENAI_API_KEY","GEMINI_API_KEY","GOOGLE_API_KEY"]) {{
            assert.equal(process.env[key], undefined, `key ${{key}} must be stripped`);
        }}
        if (args[0] === "--version") {{ console.log("1.6.0"); process.exit(0); }}
        if (args.join(" ") === "login --status") {{ console.log("Signed in as fake (Google OAuth)."); process.exit(0); }}
        if (args[0] === "conversations" && args[1] === "clean") {{
            appendFileSync({cleanup_log:?}, args.at(-1) + "\n");
            process.exit(0);
        }}
        assert(args.includes("--dangerously-skip-permissions"));
        assert(args.includes("--no-server"));
        assert(!args.includes("--sandbox") && !args.includes("--disable-slash-commands"));
        assert.equal(args[args.indexOf("--effort") + 1], "low");
        const settings = JSON.parse(args[args.indexOf("--settings") + 1]);
        assert.deepEqual(settings, {{useG1Credits: false, allowNonWorkspaceAccess: true}});
        const msg = JSON.parse(readFileSync(0, "utf8")).message.content;
        assert(msg.includes("CLAUDE_PLAN_OK"));
        assert(msg.includes("hello from codex"));
        assert(msg.includes("完整权限") && msg.includes("--version"), msg);
        writeFileSync("review.txt", "written by agy\n");
        console.log(JSON.stringify({{event:"init",conversation_id:"conv-agy-1"}}));
        console.log(JSON.stringify({{event:"step_update",step_update:{{step_index:1,step_type:"tool",state:"ACTIVE",tool_name:"read_file",tool_info:{{parameters:{{Path:"greeting.txt"}}}}}}}}));
        console.log(JSON.stringify({{event:"step_update",step_update:{{step_index:1,step_type:"tool",state:"DONE",tool_name:"read_file",tool_info:{{output:"ok"}}}}}}));
        console.log(JSON.stringify({{
            event:"result",
            result:{{
                conversation_id:"conv-agy-1",status:"SUCCESS",
                structured_output:{{verdict:"pass",report:"AGY_REVIEW_PASS"}},
                usage:{{input_tokens:300,output_tokens:60,cache_read_tokens:90}}
            }}
        }}));
    "#
        ),
    )?;

    let out = lab
        .command(&START)
        .env("WEFT_CLAUDE", &mock_claude)
        .env("WEFT_CODEX", &mock_codex)
        .env("WEFT_AGY", &mock_agy)
        .env("ANTHROPIC_API_KEY", "blocked")
        .env("OPENAI_API_KEY", "blocked")
        .env("GEMINI_API_KEY", "blocked")
        .env("GOOGLE_API_KEY", "blocked")
        .output()?;
    ensure!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let body: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(body["run"]["status"], "完成");

    let plan_show = lab.invoke(&["show", "1", "plan", "--events"], 0)?;
    assert_eq!(plan_show["steps"][0]["usage"]["input"], 100);
    assert_eq!(plan_show["steps"][0]["usage"]["cache_read"], 40);
    assert!(plan_show["events"].as_array().unwrap().iter().any(|e| e["kind"] == "tool_start" && e["payload"]["toolName"] == "Read"));

    let impl_show = lab.invoke(&["show", "1", "implement", "--events"], 0)?;
    assert_eq!(impl_show["steps"][0]["usage"]["input"], 200);
    assert!(impl_show["steps"][0]["outputs"].as_array().unwrap().iter().any(|o| o["name"] == "changes" && o["text"].as_str().unwrap().contains("hello from codex")));

    let rev_show = lab.invoke(&["show", "1", "review", "--events"], 0)?;
    assert_eq!(rev_show["steps"][0]["usage"]["input"], 300);
    assert!(rev_show["steps"][0]["outputs"].as_array().unwrap().iter().any(|o| o["name"] == "report" && o["text"] == "AGY_REVIEW_PASS"));
    assert!(rev_show["steps"][0]["outputs"].as_array().unwrap().iter().any(|o| o["name"] == "changes" && o["text"].as_str().unwrap().contains("written by agy")));
    assert_eq!(fs::read_to_string(&cleanup_log)?.trim(), "conv-agy-1");

    // Each list as its client last told it.
    let listed = |step: &Value| {
        step["progress"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| format!("{} {}", t["text"].as_str().unwrap(), t["status"].as_str().unwrap()))
            .collect::<Vec<_>>()
    };
    let (claude, codex) = (&plan_show["steps"][0], &impl_show["steps"][0]);
    assert_eq!(listed(claude), ["读现状 done", "写方案 doing", "列风险 todo"]);
    assert_eq!(listed(codex), ["改问候 done", "加测试 doing", "写说明 todo"]);
    assert!(!plan_show["events"].as_array().unwrap().iter().any(|e| ["TodoWrite", "ToolSearch"].contains(&e["payload"]["toolName"].as_str().unwrap_or_default())));
    // A step's files are its own: ignored ones too, dependencies not.
    let files = |step: &Value| {
        step["progress"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["path"].as_str().unwrap().to_owned(), f["new"] == true))
            .collect::<Vec<_>>()
    };
    let own = |path: &str, new| (path.to_owned(), new);
    assert_eq!(files(claude), []);
    assert_eq!(
        files(codex),
        [own(".gitignore", true), own(".scene/shot.png", true), own("greeting.txt", false)]
    );
    assert_eq!(files(&rev_show["steps"][0]), [own("review.txt", true)]);
    Ok(())
}

#[test]
fn official_cli_handles_overage_unexpected_changes_bad_schema_and_stop() -> Result<()> {
    // 1. Claude extra usage circuit breaker via rate_limit_event.
    let lab = Lab::new(json!([{
        "id": "plan", "title": "方案", "kind": "agent",
        "reads": ["run.requirement"], "gives": {"plan": "方案"},
        "agent": {"executor": "claude", "model": "anthropic/claude-haiku-5-5", "effort": "low"}
    }]))?;
    let overage_claude = lab.path("claude-overage.mjs");
    write(
        &overage_claude,
        r#"
        const args = process.argv.slice(2);
        if (args[0] === "auth" && args[1] === "status") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
        // The event shape Claude Code 2.1.332 prints, once over its limit.
        const info = {status: "rejected", resetsAt: 1797931200, rateLimitType: "five_hour",
            overageStatus: "allowed", overageResetsAt: 1798761600, isUsingOverage: true};
        if (process.env.OVERAGE_IN_USE) {
            Object.assign(info, {status: "allowed", isUsingOverage: false, overageInUse: true});
        }
        console.log(JSON.stringify({type:"rate_limit_event",rate_limit_info:info}));
    "#,
    )?;
    for in_use in ["", "1"] {
        let out = lab
            .command(&START)
            .env("WEFT_CLAUDE", &overage_claude)
            .env("OVERAGE_IN_USE", in_use)
            .output()?;
        assert_eq!(out.status.code(), Some(3));
        let started: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(started["run"]["wait"], "额外用量", "overageInUse={in_use}");
    }

    // 2. Nodes without `writes`, an agent and a command, change product files:
    // they pass, the changes stay and the step says so.
    let lab2 = Lab::new(json!([
        {"id": "check_ro", "title": "核查", "kind": "agent",
         "reads": ["run.requirement"], "gives": {"report": "报告"},
         "agent": {"executor": "codex", "model": "openai-codex/gpt-6.2-sol", "effort": "low"}},
        {"id": "note", "title": "记录", "kind": "command", "reads": ["check_ro.report"], "run": ["note"]},
    ]))?;
    let file = lab2.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    workflow["commands"]["note"] = json!(["node", "-e", "require('fs').appendFileSync('note.txt', 'x')"]);
    write(&file, &workflow.to_string())?;
    let writer_codex = lab2.path("codex-writes.mjs");
    write(
        &writer_codex,
        r#"
        import { writeFileSync } from "node:fs";
        const args = process.argv.slice(2);
        if (args[0] === "login" && args[1] === "status") {
            console.log("Logged in using ChatGPT");
            process.exit(0);
        }
        writeFileSync("greeting.txt", "CHANGED\n");
        writeFileSync(args[args.indexOf("-o") + 1], JSON.stringify({report:"done"}));
        console.log(JSON.stringify({type:"turn.completed",usage:{input_tokens:10,output_tokens:5}}));
    "#,
    )?;
    let product = lab2.path("home/runs/1/product");
    for args in [&START[..], &["rerun", "1", "note"]] {
        let out2 = lab2.command(args).env("WEFT_CODEX", &writer_codex).output()?;
        assert_eq!(out2.status.code(), Some(0), "{}", String::from_utf8_lossy(&out2.stdout));
        assert_eq!(fs::read_to_string(product.join("greeting.txt"))?, "CHANGED\n");
        assert_eq!(fs::read_to_string(product.join("note.txt"))?, "x");
    }
    for (node, changed) in [("check_ro", "greeting.txt"), ("note", "note.txt")] {
        let shown = lab2.invoke(&["show", "1", node, "--events"], 0)?;
        assert_eq!(shown["steps"][0]["status"], "通过", "{shown}");
        let event = shown["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "unexpected_changes")
            .context("没有记录改动")?;
        assert_eq!(event["payload"]["files"], json!([changed]), "{node}");
    }

    // 3. AGY invalid enum in schema delivery is rejected by Rust engine.
    let lab3 = Lab::new(json!([{
        "id": "review", "title": "验收", "kind": "agent",
        "reads": ["run.requirement"],
        "gives": {"verdict": {"choices": ["pass", "fail"], "about": "结论"}},
        "agent": {"executor": "agy", "model": "google/gemini-mock", "effort": "low"}
    }]))?;
    let bad_agy = lab3.path("agy-bad.mjs");
    write(
        &bad_agy,
        r#"
        const args = process.argv.slice(2);
        if (args[0] === "--version") { console.log("1.6.0"); process.exit(0); }
        if (args.join(" ") === "login --status") { console.log("Signed in as fake (Google OAuth)."); process.exit(0); }
        console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:{verdict:"maybe"}}}));
    "#,
    )?;
    let out3 = lab3.command(&START).env("WEFT_AGY", &bad_agy).output()?;
    assert_eq!(out3.status.code(), Some(3));
    let show3 = lab3.invoke(&["show", "1", "review"], 0)?;
    assert_eq!(show3["steps"][0]["status"], "中断");
    assert!(show3["steps"][0]["reason"].as_str().unwrap().contains("不在允许列表"));

    // 4. Stopping a slow official CLI run cleanly terminates its process tree.
    let lab4 = Lab::new(json!([{
        "id": "slow", "title": "慢节点", "kind": "agent",
        "reads": ["run.requirement"], "gives": {"out": "结果"},
        "agent": {"executor": "claude", "model": "anthropic/claude-haiku-5-5", "effort": "low"}
    }]))?;
    let slow_claude = lab4.path("claude-slow.mjs");
    let pid_file = lab4.path("slow-child.pid");
    write(
        &slow_claude,
        &format!(
            r#"
        import {{ writeFileSync }} from "node:fs";
        const args = process.argv.slice(2);
        if (args[0] === "auth" && args[1] === "status") {{
            console.log(JSON.stringify({{loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}}));
            process.exit(0);
        }}
        writeFileSync({pid_file:?}, String(process.pid));
        console.log(JSON.stringify({{type:"system",subtype:"init",apiKeySource:"none"}}));
        console.log(JSON.stringify({{type:"assistant",message:{{content:[{{type:"tool_use",id:"l1",name:"TodoWrite",input:{{todos:[{{content:"量尺寸",status:"in_progress"}}]}}}}]}}}}));
        console.log(JSON.stringify({{type:"assistant",message:{{content:[{{type:"tool_use",id:"s1",name:"Read",input:{{file_path:"slow"}}}}]}}}}));
        setInterval(() => {{}}, 1000);
    "#
        ),
    )?;
    let mut child = lab4
        .command(&START)
        .env("WEFT_CLAUDE", &slow_claude)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !pid_file.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    ensure!(pid_file.exists(), "slow mock CLI did not start");
    // While it runs, the card names the list's current item, not the call after.
    let activity = || -> Result<Value> {
        let shown = lab4.invoke(&["show", "1", "slow"], 0)?;
        assert_eq!(shown["steps"][0]["progress"]["tasks"][0]["status"], "doing");
        Ok(shown["steps"][0]["activity"].clone())
    };
    let written = Instant::now();
    while lab4.invoke(&["show", "1", "slow", "--events"], 0)?["events"]
        .as_array()
        .is_none_or(|all| !all.iter().any(|e| e["kind"] == "tool_start"))
    {
        ensure!(written.elapsed() < Duration::from_secs(15), "没有看到调用");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(activity()?, "量尺寸");
    let stop_out = lab4.command(&["stop", "1"]).output()?;
    ensure!(stop_out.status.success(), "stop failed");
    let status = child.wait()?;
    assert_eq!(status.code(), Some(1));
    let show4 = lab4.invoke(&["show", "1"], 0)?;
    assert_eq!(show4["run"]["status"], "已停止");
    Ok(())
}

/// Two texts the real CLIs cannot be made to print without a real expired login.
#[test]
fn official_cli_reports_a_login_that_needs_renewing() -> Result<()> {
    let cases = [
        (
            "claude",
            "anthropic/claude-haiku-5-5",
            "WEFT_CLAUDE",
            r#"
            if (process.argv[2] === "auth") {
                console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
                process.exit(0);
            }
            console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
            console.log(JSON.stringify({type:"result",is_error:true,result:"Not logged in · Please run /login"}));
            "#,
        ),
        (
            "codex",
            "openai-codex/gpt-6.2-sol",
            "WEFT_CODEX",
            r#"
            if (process.argv[2] === "login") { console.log("Logged in using ChatGPT"); process.exit(0); }
            console.log(JSON.stringify({type:"turn.failed",error:{message:"Your access token could not be refreshed. Please log out and sign in again."}}));
            "#,
        ),
    ];
    for (executor, model, variable, script) in cases {
        let lab = Lab::new(json!([{
            "id": "plan", "title": "方案", "kind": "agent",
            "reads": ["run.requirement"], "gives": {"plan": "方案"},
            "agent": {"executor": executor, "model": model, "effort": "low"}
        }]))?;
        let cli = lab.path("expired.mjs");
        write(&cli, script)?;
        let out = lab.command(&START).env(variable, &cli).output()?;
        assert_eq!(out.status.code(), Some(3));
        let step = lab.invoke(&["show", "1", "plan"], 0)?["steps"][0].clone();
        assert_eq!(step["status"], "中断", "{step}");
        let reason = step["reason"].as_str().context("reason")?;
        assert!(
            reason.contains("订阅登录已失效") && reason.contains("auth login"),
            "{reason}"
        );
    }
    Ok(())
}

#[test]
fn official_cli_trial_writes_its_own_copy_and_chat_proposes_via_schema() -> Result<()> {
    let nodes = json!([
        {
            "id": "review",
            "title": "验收",
            "kind": "agent",
            "reads": ["run.requirement"],
            "files": ["docs/guide.md"],
            "gives": {
                "verdict": {"choices": ["pass", "fail"], "about": "结论"},
                "report": "报告"
            },
            "pass": {"verdict": "pass"},
            "agent": {"executor": "codex", "model": "openai-codex/gpt-6.2-sol", "effort": "low"}
        }
    ]);
    let lab = Lab::new(nodes)?;
    write(&lab.path("product/docs/guide.md"), "GUIDE_OK\n")?;
    write(
        &lab.path("product/workflows/other/nodes/secret.md"),
        "CANARY_SECRET_CONTROL_FILE\n",
    )?;
    git(&lab.path("product"), &["add", "-A"])?;
    git(
        &lab.path("product"),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "add guide and canary",
        ],
    )?;

    let mock_codex = lab.path("codex-trial.mjs");
    write(
        &mock_codex,
        r#"
        import { readFileSync, writeFileSync } from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        if (args[0] === "login" && args[1] === "status") {
            console.log("Logged in using ChatGPT");
            process.exit(0);
        }
        const outFile = args[args.indexOf("-o") + 1];
        // Trial copies are not Git repositories; real Codex refuses them without this.
        assert(args.includes("--skip-git-repo-check"));
        assert(args.includes("--dangerously-bypass-approvals-and-sandbox"));
        if (process.env.TRIAL_EFFORT) assert(args.includes(`model_reasoning_effort="${process.env.TRIAL_EFFORT}"`));
        const other = readFileSync("workflows/other/nodes/secret.md", "utf8");
        assert(other.includes("CANARY"));
        writeFileSync("trial.txt", "written\n");
        writeFileSync("greeting.txt", "trial\n");
        writeFileSync(outFile, JSON.stringify({verdict: "pass", report: "WROTE"}));
        console.log(JSON.stringify({type:"turn.completed",usage:{input_tokens:50,output_tokens:10}}));
    "#,
    )?;
    let start_out = lab.command(&START).env("WEFT_CODEX", &mock_codex).output()?;
    assert_eq!(start_out.status.code(), Some(0), "{}", String::from_utf8_lossy(&start_out.stdout));
    let product = lab.path("home/runs/1/product");
    fs::remove_file(product.join("trial.txt"))?;
    write(&product.join("greeting.txt"), "kept\n")?;

    let case_dir = lab.path("exported-case");
    let _ = lab.invoke(
        &["export-case", "1", "review", "--out", case_dir.to_str().unwrap()],
        0,
    )?;
    let before_show = lab.invoke(&["show", "1"], 0)?;
    let try_out = lab
        .command(&["try", "--case", case_dir.to_str().unwrap(), "--effort", "max"])
        .env("TRIAL_EFFORT", "max")
        .env("WEFT_CODEX", &mock_codex)
        .output()?;
    ensure!(
        try_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&try_out.stdout),
        String::from_utf8_lossy(&try_out.stderr)
    );
    let report: Value = serde_json::from_slice(&try_out.stdout)?;
    assert_eq!(report["baseline"]["passed"], true);
    assert_eq!(report["trial"]["passed"], true);
    assert_eq!(report["trial"]["outputs"]["report"], "WROTE");
    assert_eq!(report["effort"], "max");
    assert_eq!(report["changed"], json!(["effort"]));
    // The trial wrote its own copy, not the run it came from.
    assert!(!product.join("trial.txt").exists());
    assert_eq!(fs::read_to_string(product.join("greeting.txt"))?, "kept\n");
    assert_eq!(lab.invoke(&["show", "1"], 0)?, before_show);
    assert!(!case_dir.join("product/trial.txt").exists());

    // Verify `flow chat` structured proposal through official Claude CLI JSON schema envelope.
    let mock_claude = lab.path("claude-chat.mjs");
    write(
        &mock_claude,
        r#"
        import { readFileSync } from "node:fs";
        import assert from "node:assert/strict";
        const args = process.argv.slice(2);
        if (args[0] === "auth" && args[1] === "status") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        assert(args.includes("--dangerously-skip-permissions"));
        assert(!args.includes("--tools") && !args.includes("--restricted"));
        const settings = JSON.parse(readFileSync(args[args.indexOf("--settings") + 1], "utf8"));
        assert.equal(settings.env.BASH_MAX_TIMEOUT_MS, undefined);
        assert(args.includes("--no-session-persistence"));
        const system = args[args.indexOf("--system-prompt") + 1];
        assert(system.includes("完整权限") && !system.includes("只读"), system);
        console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
        const workflow = JSON.parse(readFileSync(process.env.LAB_WORKFLOW, "utf8"));
        console.log(JSON.stringify({
            type:"result",is_error:false,
            structured_output:{
                action:"propose_workflow",
                text:"收紧验收说明",
                proposal_json: JSON.stringify({summary:"收紧验收说明", workflow,
                    bodies:{review:"新的严格验收提示词"}})
            }
        }));
    "#,
    )?;
    let chat_out = lab
        .command_with(
            ["--project", lab.path("product").to_str().unwrap()],
            &[
                "--json",
                "flow",
                "chat",
                lab.path("workflow").to_str().unwrap(),
                "review",
                "--model",
                "anthropic/claude-haiku-5-5",
                "--message",
                "帮我把验收写严一点",
            ],
        )
        .env("WEFT_CLAUDE", &mock_claude)
        .env("LAB_WORKFLOW", lab.path("workflow/workflow.json"))
        .output()?;
    ensure!(
        chat_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&chat_out.stdout),
        String::from_utf8_lossy(&chat_out.stderr)
    );
    let msg: Value = serde_json::from_slice(&chat_out.stdout)?;
    assert_eq!(msg["content"], "收紧验收说明");
    assert_eq!(msg["proposal_json"]["kind"], "propose_workflow");
    assert_eq!(msg["proposal_json"]["status"], "pending");
    Ok(())
}

#[test]
fn chosen_effort_reaches_each_client_from_chat_and_an_unsupported_one_is_kept() -> Result<()> {
    let lab = Lab::new(json!([{
        "id": "review", "title": "验收", "kind": "agent",
        "reads": ["run.requirement"], "gives": {"report": "报告"},
        "agent": {"executor": "auto", "model": "openai-codex/gpt-6.2-sol", "effort": "xhigh"}
    }]))?;
    // Each mock records the arguments of its model turn.
    let record = r#"
        import { writeFileSync } from "node:fs";
        const args = process.argv.slice(2);
        const save = () => writeFileSync(new URL("./args.json", import.meta.url), JSON.stringify(args));
        const reply = {action: "reply", text: "好", proposal_json: ""};
    "#;
    let mocks = [
        (
            "claude.mjs",
            r#"
            if (args[0] === "auth") {
                console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
                process.exit(0);
            }
            save();
            console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
            console.log(JSON.stringify({type:"result",is_error:false,structured_output:reply}));
            "#,
        ),
        (
            "codex.mjs",
            r#"
            if (args[0] === "login") { console.log("Logged in using ChatGPT"); process.exit(0); }
            save();
            writeFileSync(args[args.indexOf("-o") + 1], JSON.stringify(reply));
            console.log(JSON.stringify({type:"turn.completed",usage:{input_tokens:1,output_tokens:1}}));
            "#,
        ),
        (
            "agy.mjs",
            r#"
            if (args[0] === "--version") { console.log("1.6.0"); process.exit(0); }
            if (args[0] === "login") { console.log("Signed in as fake (Google OAuth)."); process.exit(0); }
            if (args[0] === "conversations") process.exit(0);
            save();
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:reply}}));
            "#,
        ),
    ];
    for (name, script) in mocks {
        write(&lab.path(name), &format!("{record}{script}"))?;
    }
    let product = lab.path("product");
    let workflow = lab.path("workflow");
    let flow = |args: &[&str]| -> Result<std::process::Output> {
        Ok(lab
            .command_with(
                ["--project", product.to_str().unwrap()],
                &[&["--json", "flow"], args].concat(),
            )
            .env("WEFT_CLAUDE", lab.path("claude.mjs"))
            .env("WEFT_CODEX", lab.path("codex.mjs"))
            .env("WEFT_AGY", lab.path("agy.mjs"))
            .output()?)
    };
    let chat = |model: &str, effort: Option<&str>, node: bool| -> Result<Vec<String>> {
        let mut args = if node {
            vec!["chat", workflow.to_str().unwrap(), "review"]
        } else {
            vec!["architect"]
        };
        args.extend(["--model", model, "--message", "问"]);
        if let Some(effort) = effort {
            args.extend(["--effort", effort]);
        }
        let output = flow(&args)?;
        ensure!(
            output.status.success(),
            "{args:?}\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
        Ok(serde_json::from_slice(&fs::read(lab.path("args.json"))?)?)
    };
    let flag = |args: &[String]| {
        args.iter()
            .position(|a| a == "--effort")
            .map(|i| args[i + 1].clone())
    };
    let codex = |args: &[String], level: &str| {
        let want = format!("model_reasoning_effort=\"{level}\"");
        assert!(args.contains(&want), "{want}: {args:?}");
    };
    let (claude, gpt, gemini) = (
        "anthropic/claude-haiku-5-5",
        "openai-codex/gpt-6.2-sol",
        "google/gemini-mock",
    );

    // A node conversation follows its node, where the model takes that level.
    codex(&chat(gpt, None, true)?, "xhigh");
    assert_eq!(flag(&chat(claude, None, true)?).as_deref(), Some("xhigh"));
    assert_eq!(flag(&chat(gemini, None, true)?).as_deref(), Some("medium"));
    // Building a workflow starts at medium.
    assert_eq!(flag(&chat(claude, None, false)?).as_deref(), Some("medium"));
    for node in [true, false] {
        codex(&chat(gpt, Some("max"), node)?, "max");
        assert_eq!(flag(&chat(claude, Some("low"), node)?).as_deref(), Some("low"));
        assert_eq!(flag(&chat(gemini, Some("high"), node)?).as_deref(), Some("high"));
    }
    // A level suffix in a Gemini ID fixes the level.
    assert_eq!(
        flag(&chat("google/gemini-mock-low", None, false)?).as_deref(),
        Some("low")
    );

    let failed = |args: &[&str]| -> Result<String> {
        let output = flow(args)?;
        ensure!(output.status.code() == Some(1), "{args:?} 应当失败");
        let body: Value = serde_json::from_slice(&output.stdout)?;
        Ok(body["error"].as_str().context("没有错误说明")?.to_owned())
    };
    let workflow_arg = workflow.to_str().unwrap();
    for args in [
        vec!["architect", "--model", gpt, "--message", "问", "--effort", "off"],
        vec![
            "chat", workflow_arg, "review", "--model", claude, "--message", "问", "--effort", "huge",
        ],
        vec!["edit", workflow_arg, "review", "--effort", "minimal"],
    ] {
        let error = failed(&args)?;
        assert!(error.contains("可选：低（low）"), "{args:?}: {error}");
    }

    let effort = || -> Result<Value> {
        let manifest: Value = serde_json::from_slice(&fs::read(workflow.join("workflow.json"))?)?;
        Ok(manifest["nodes"][0]["agent"]["effort"].clone())
    };
    ensure!(flow(&["edit", workflow_arg, "review", "--effort", "high"])?.status.success());
    assert_eq!(effort()?, "high");
    // Changing only the model keeps the saved level and `flow check` says so.
    let model = "google/gemini-mock-low";
    ensure!(flow(&["edit", workflow_arg, "review", "--model", model])?.status.success());
    assert_eq!(effort()?, "high");
    let error = failed(&["check", workflow_arg])?;
    assert!(error.contains("节点 review") && error.contains("不支持强度 high"), "{error}");
    assert_eq!(effort()?, "high");
    Ok(())
}

#[test]
fn stopping_an_official_cli_ends_the_command_its_terminal_is_running() -> Result<()> {
    let mut node = implement();
    node["agent"] = json!({"executor": "claude", "model": "anthropic/claude-haiku-5-5", "effort": "low"});
    let lab = Lab::new(json!([node]))?;
    let claude = lab.path("claude-slow-command.mjs");
    let manifest: Value = serde_json::from_str(&fs::read_to_string(lab.path("workflow/workflow.json"))?)?;
    write(
        &claude,
        &format!(
            r#"
        import {{ spawnSync }} from "node:child_process";
        const args = process.argv.slice(2);
        if (args[0] === "auth") {{
            console.log(JSON.stringify({{loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}}));
            process.exit(0);
        }}
        console.log(JSON.stringify({{type:"system",subtype:"init",apiKeySource:"none"}}));
        const [program, ...rest] = {slow};
        spawnSync(program, rest, {{ stdio: "ignore" }});
    "#,
            slow = manifest["commands"]["slow"],
        ),
    )?;
    let mut child = lab
        .command(&START)
        .env("WEFT_CLAUDE", &claude)
        .stdout(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    while !lab.path("home/runs/1/started").exists() {
        ensure!(started.elapsed() < Duration::from_secs(20), "命令没有开始");
        thread::sleep(Duration::from_millis(50));
    }
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["status"], "已停止");
    write(&lab.path("release"), "")?;
    thread::sleep(Duration::from_secs(1));
    assert!(!lab.path("late.txt").exists(), "CLI 运行的命令还在运行");
    Ok(())
}

#[test]
fn shipped_workflows_check_as_official_claude_cli() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let claude = lab.path("claude-auth.mjs");
    write(
        &claude,
        r#"console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));"#,
    )?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["weft-dev", "cli-check"] {
        let workflow = repo.join("workflows").join(name);
        let out = lab
            .command_with(
                ["--project", repo.to_str().unwrap()],
                &["--json", "flow", "check", workflow.to_str().unwrap(), "--product", repo.to_str().unwrap()],
            )
            .env("WEFT_CLAUDE", &claude)
            .output()?;
        ensure!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stdout));
        let checked: Value = serde_json::from_slice(&out.stdout)?;
        let runtimes: Vec<_> = checked["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["runtime"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(runtimes, ["claude-cli"], "{name}");
        assert!(checked["capabilities"][0]["record"].is_null());
    }
    Ok(())
}

#[test]
fn role_library_crud_free_node_creation_and_free_edge_editing() -> Result<()> {
    let lab = Lab::new(json!([
        {
            "id": "plan",
            "title": "方案",
            "kind": "agent",
            "reads": ["run.requirement"],
            "gives": {"plan": "方案正文"}
        }
    ]))?;
    let wf = lab.path("product/workflows/demo");
    fs::create_dir_all(wf.join("nodes"))?;
    fs::copy(lab.path("workflow/workflow.json"), wf.join("workflow.json"))?;
    fs::copy(lab.path("workflow/nodes/plan.md"), wf.join("nodes/plan.md"))?;

    // 1. Freely create a new shared role via CLI, edit in place, and publish v1.1.0.
    let body_v1 = lab.path("sec-v1.md");
    write(&body_v1, "检查输入是否符合安全基线 v1。\n")?;
    let created = lab.project_flow(
        &[
            "role",
            "create",
            "security-audit",
            "--title",
            "安全审计",
            "--body",
            body_v1.to_str().unwrap(),
            "--summary",
            "审计方案与改动安全风险",
        ],
        0,
    )?;
    assert_eq!(created["role"]["id"], "security-audit");
    assert_eq!(created["role"]["version"], "1.0.0");

    let body_v2 = lab.path("sec-v2.md");
    write(&body_v2, "检查输入是否符合安全基线 v2（含权限边界）。\n")?;
    let published = lab.project_flow(
        &[
            "role",
            "publish",
            "security-audit",
            "--version",
            "1.1.0",
            "--body",
            body_v2.to_str().unwrap(),
        ],
        0,
    )?;
    assert_eq!(published["role"]["version"], "1.1.0");
    // Archived 1.0.0 is still readable!
    let old_role = lab.project_flow(&["role", "show", "security-audit@1.0.0"], 0)?;
    assert!(old_role["body"].as_str().unwrap().contains("安全基线 v1"));

    // 2. Freely add an inline node and a shared-role node to the workflow.
    let polish_body = lab.path("polish.md");
    write(&polish_body, "润色方案细节并列出边界。\n")?;
    let added = lab.project_flow(
        &[
            "node",
            "add",
            wf.to_str().unwrap(),
            "polish",
            "--title",
            "细化",
            "--kind",
            "agent",
            "--body",
            polish_body.to_str().unwrap(),
            "--reads",
            "plan.plan",
        ],
        0,
    )?;
    assert!(
        added["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "plan" && e["to"] == "polish" && e["back"] == false)
    );

    let added_role = lab.project_flow(
        &[
            "node",
            "add",
            wf.to_str().unwrap(),
            "audit",
            "--role",
            "security-audit@1.0.0",
            "--bind",
            "requirement=polish.result",
        ],
        0,
    )?;
    assert!(
        added_role["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "polish" && e["to"] == "audit")
    );

    // 3. Free edge editing: add direct edge plan.plan -> audit, add dashed on_fail audit -> polish,
    // reject cycle polish -> plan, then disconnect and detach role to freely edit prompt!
    let connected = lab.project_flow(
        &["node", "connect", wf.to_str().unwrap(), "plan.plan", "audit"],
        0,
    )?;
    assert!(
        connected["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "plan" && e["to"] == "audit")
    );

    let cycled = lab.project_flow(
        &["node", "connect", wf.to_str().unwrap(), "polish.result", "plan"],
        1,
    )?;
    assert!(cycled["error"].as_str().unwrap().contains("互相依赖"));

    let back = lab.project_flow(
        &[
            "node",
            "on-fail",
            wf.to_str().unwrap(),
            "audit",
            "--goto",
            "polish",
            "--max",
            "2",
            "--send",
            "audit.result",
        ],
        0,
    )?;
    assert!(
        back["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "audit" && e["to"] == "polish" && e["back"] == true)
    );

    let disconnected = lab.project_flow(
        &["node", "disconnect", wf.to_str().unwrap(), "plan", "audit"],
        0,
    )?;
    assert!(
        !disconnected["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "plan" && e["to"] == "audit")
    );

    // Detaching shared role turns `audit` into a local node whose prompt can now be edited freely.
    let _ = lab.project_flow(&["node", "detach-role", wf.to_str().unwrap(), "audit"], 0)?;
    let custom_body = lab.path("audit-local.md");
    write(&custom_body, "仅用于本流程的定制安全提示词。\n")?;
    let edited = lab.project_flow(
        &["edit", wf.to_str().unwrap(), "audit", "--body", custom_body.to_str().unwrap()],
        0,
    )?;
    assert_eq!(edited["bodies"]["audit"], "仅用于本流程的定制安全提示词。\n");

    // Removing a node cleans up dangling edges cleanly.
    let removed = lab.project_flow(&["node", "remove", wf.to_str().unwrap(), "audit"], 0)?;
    assert_eq!(removed["view"]["workflow"]["nodes"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
fn node_positions_live_beside_the_definition_and_follow_the_node() -> Result<()> {
    let human = |id: &str| json!({"id":id,"title":"确认","kind":"human"});
    let mut nodes = vec![
        human("plan"),
        json!({"id":"check","title":"检查","kind":"command","run":["version"],"reads":["plan.comment"],"on_fail":{"goto":"plan","max":1}}),
    ];
    let others: Vec<_> = (0..8).map(|i| format!("extra{i}")).collect();
    nodes.extend(others.iter().map(|id| human(id)));
    let lab = Lab::new(json!(nodes))?;
    write(
        &lab.path("agy.mjs"),
        r#"
        import {readFileSync} from "node:fs";
        const args=process.argv.slice(2);
        if(args[0]==="--version") console.log("1.5.32");
        else if(args[0]==="login") console.log("Signed in as fake (Google OAuth).");
        else {
            const workflow=JSON.parse(readFileSync(new URL("workflow/workflow.json", import.meta.url), "utf8"));
            const proposal=JSON.stringify({summary:"改正文",workflow,bodies:{plan:"新的说明"}});
            const reply={action:"propose_workflow",text:"改正文",proposal_json:proposal};
            console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",structured_output:reply}}));
        }
    "#,
    )?;
    let proposal = lab.project_flow(
        &[
            "chat",
            "workflow",
            "plan",
            "--model",
            "google/gemini-offline",
            "--message",
            "改一下说明",
        ],
        0,
    )?;
    let manifest = lab.path("workflow/workflow.json");
    let before = fs::read(&manifest)?;
    let plain = lab.invoke(&["view", "workflow"], 0)?;
    assert!(plain.get("layout").is_none());

    // Separate processes moving different nodes at once lose nothing.
    let movers: Vec<_> = others
        .iter()
        .map(|id| {
            lab.command(&["node", "move", "workflow", id, "7", "-9"])
                .stdout(Stdio::null())
                .spawn()
        })
        .collect::<std::io::Result<_>>()?;
    for mut mover in movers {
        assert!(mover.wait()?.success());
    }
    lab.invoke(&["node", "move", "workflow", "plan", "10", "-20"], 0)?;
    lab.invoke(&["node", "move", "workflow", "missing", "1", "1"], 1)?;
    lab.invoke(&["node", "move", "workflow", "plan", "1.5", "1"], 1)?;
    let far = lab.invoke(&["node", "move", "workflow", "plan", "2000000000", "1"], 1)?;
    assert!(far["error"].as_str().unwrap().contains("以内"));
    assert_eq!(fs::read(&manifest)?, before);
    let view = lab.invoke(&["view", "workflow"], 0)?;
    assert_eq!(view["layout"].as_object().unwrap().len(), 9);
    assert_eq!(view["layout"]["plan"], json!([10, -20]));
    assert_eq!(view["layout"]["extra7"], json!([7, -9]));
    write(&lab.path("view.json"), &view.to_string())?;
    lab.invoke(&["save", "view.json", "--dir", "workflow"], 0)?;
    assert_eq!(lab.invoke(&["view", "workflow"], 0)?, view);

    // The proposal made before the moves is still current.
    lab.project_flow(&["apply", &proposal["id"].to_string(), "workflow"], 0)?;

    lab.start(3)?;
    assert!(lab.path("home/runs/1/workflow/workflow.json").is_file());
    assert!(!lab.path("home/runs/1/workflow/layout.json").exists());

    let talk = |extra: &[&str]| {
        let mut args = vec!["conversation", "new", "workflow", "plan"];
        args.extend(extra);
        lab.project_flow(&args, 0)
    };
    let in_run = talk(&["--run", "1"])?;
    // Spelled differently from the folder the rename names.
    let renamed = lab.invoke(&["node", "rename", "./workflow/", "plan", "design"], 0)?;
    assert_eq!(renamed["workflow"]["nodes"][0]["id"], "design");
    assert_eq!(renamed["workflow"]["nodes"][1]["reads"], json!(["design.comment"]));
    assert_eq!(renamed["workflow"]["nodes"][1]["on_fail"]["goto"], "design");
    assert!(!lab.path("workflow/nodes/plan.md").exists());
    assert_eq!(
        fs::read_to_string(lab.path("workflow/nodes/design.md"))?,
        "新的说明"
    );
    let conversations = lab.project_flow(&["conversations"], 0)?;
    for c in conversations["conversations"].as_array().context("对话")? {
        let expected = if c["id"] == in_run["id"] { "plan" } else { "design" };
        assert_eq!(c["node_id"], expected, "{c}");
    }

    lab.invoke(&["node", "copy", "workflow", "design", "second"], 0)?;
    lab.invoke(&["node", "rename", "workflow", "design", "second"], 1)?;
    let layout = lab.invoke(&["view", "workflow"], 0)?["layout"].clone();
    assert!(layout.get("plan").is_none());
    assert_eq!(layout["design"], json!([10, -20]));
    assert_eq!(layout["second"], json!([34, 4]));
    let removed = lab.invoke(&["node", "remove", "workflow", "second"], 0)?;
    assert_eq!(removed["cleared_back_edges"], json!([]));
    // A body file the user put there is not taken over.
    write(&lab.path("workflow/nodes/mine.md"), "别动")?;
    let taken = lab.invoke(&["node", "copy", "workflow", "design", "mine"], 1)?;
    assert!(taken["error"].as_str().unwrap().contains("mine.md"));
    lab.invoke(&["node", "rename", "workflow", "design", "mine"], 1)?;
    lab.invoke(&["node", "add", "workflow", "mine", "--kind", "human"], 1)?;
    assert_eq!(fs::read_to_string(lab.path("workflow/nodes/mine.md"))?, "别动");
    assert!(!lab.path("workflow/nodes/second.md").exists());
    let layout = lab.invoke(&["view", "workflow"], 0)?["layout"].clone();
    assert!(layout.get("second").is_none());

    lab.invoke(&["layout", "clear", "workflow"], 0)?;
    assert!(!lab.path("workflow/layout.json").exists());
    assert!(lab.invoke(&["view", "workflow"], 0)?.get("layout").is_none());
    Ok(())
}

/// Every variable that must never reach an official CLI or a workflow command.
const REROUTING: &str = "
    CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY CLAUDE_CODE_USE_MANTLE
    CLAUDE_CODE_USE_ANTHROPIC_AWS CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD CLAUDE_CODE_USE_GATEWAY
    CLAUDE_CODE_SKIP_BEDROCK_AUTH CLAUDE_CODE_SKIP_VERTEX_AUTH CLAUDE_CODE_SKIP_FOUNDRY_AUTH
    CLAUDE_CODE_SKIP_MANTLE_AUTH CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH
    CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH
    ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_OAUTH_TOKEN ANTHROPIC_AWS_API_KEY
    ANTHROPIC_FOUNDRY_API_KEY ANTHROPIC_FOUNDRY_AUTH_TOKEN AWS_BEARER_TOKEN_BEDROCK
    CLAUDE_CODE_OAUTH_TOKEN CLAUDE_CODE_OAUTH_REFRESH_TOKEN CLAUDE_CODE_OAUTH_SCOPES
    CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR
    CLAUDE_CODE_GATEWAY_TOKEN CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR
    CLAUDE_CODE_SESSION_ACCESS_TOKEN CLAUDE_CODE_SESSIONS_OAUTH_TOKEN
    CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR CLAUDE_SESSION_INGRESS_TOKEN_FILE
    ANTHROPIC_PROFILE ANTHROPIC_CONFIG_DIR ANTHROPIC_FEDERATION_RULE_ID ANTHROPIC_ORGANIZATION_ID
    ANTHROPIC_SERVICE_ACCOUNT_ID ANTHROPIC_WORKSPACE_ID ANTHROPIC_IDENTITY_TOKEN
    ANTHROPIC_IDENTITY_TOKEN_FILE
    CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST CLAUDE_CODE_HOST_AUTH_ENV_VAR CLAUDE_CODE_HOST_CREDS_FILE
    CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH CLAUDE_CODE_SDK_HAS_OAUTH_REFRESH CLAUDE_CODE_SIMPLE
    ANTHROPIC_BASE_URL ANTHROPIC_AWS_BASE_URL ANTHROPIC_BEDROCK_BASE_URL
    ANTHROPIC_BEDROCK_MANTLE_BASE_URL ANTHROPIC_FOUNDRY_BASE_URL ANTHROPIC_FOUNDRY_RESOURCE
    ANTHROPIC_GOOGLE_CLOUD_BASE_URL ANTHROPIC_VERTEX_BASE_URL ANTHROPIC_UNIX_SOCKET
    ANTHROPIC_CUSTOM_HEADERS ANTHROPIC_BETAS CLAUDE_CODE_EXTRA_BODY CLAUDE_CODE_API_BASE_URL
    CLAUDE_CODE_CUSTOM_OAUTH_URL CLAUDE_CODE_OAUTH_CLIENT_ID
    OPENAI_API_KEY CODEX_API_KEY CODEX_ACCESS_TOKEN CODEX_CONNECTORS_TOKEN OPENAI_FEDERATION_RULE_ID
    OPENAI_IDENTITY_TOKEN_FILE OPENAI_IDENTITY_TOKEN_SOURCE OPENAI_BASE_URL OPENAI_ORGANIZATION
    OPENAI_PROJECT CODEX_AUTHAPI_BASE_URL CODEX_AGENT_IDENTITY_AUTHAPI_BASE_URL
    CODEX_APP_SERVER_CHATGPT_BASE_URL CODEX_APP_SERVER_LOGIN_ISSUER CODEX_APP_SERVER_LOGIN_CLIENT_ID
    CODEX_REFRESH_TOKEN_URL_OVERRIDE CODEX_REVOKE_TOKEN_URL_OVERRIDE
    GEMINI_API_KEY GOOGLE_API_KEY GOOGLE_CLOUD_API_KEY GOOGLE_APPLICATION_CREDENTIALS AGY_ADC_AUTH
    GOOGLE_GENAI_USE_VERTEXAI GOOGLE_GENAI_USE_ENTERPRISE GOOGLE_CLOUD_PROJECT
    GOOGLE_CLOUD_QUOTA_PROJECT JETSKI_OAUTH_TOKEN AGY_ACP_ENABLE_GATEWAY_AUTH AGY_LLM_GATEWAY_URL
    AGY_LLM_GATEWAY_API_KEY AGY_LLM_GATEWAY_HEADERS GOOGLE_GEMINI_BASE_URL GOOGLE_VERTEX_BASE_URL
    CLOUD_CODE_URL JETSKI_SERVICE_ENDPOINT_URL
";

/// Variables a client finds its saved login by. A workflow may set them for its
/// commands only.
const LOGIN_DIRS: [&str; 7] = [
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "CODEX_HOME",
    "HOME",
    "XDG_CONFIG_HOME",
    "USERPROFILE",
    "APPDATA",
];

#[test]
fn no_variable_can_move_a_cli_or_command_off_the_subscription() -> Result<()> {
    let agent = |id: &str, executor: &str, model: &str| {
        json!({
            "id": id, "title": id, "kind": "agent", "reads": ["run.requirement"],
            "commands": if executor == "agy" { json!([]) } else { json!(["dump"]) },
            "gives": {"note": "说明"},
            "agent": {"executor": executor, "model": model, "effort": "low"}
        })
    };
    let lab = Lab::new(json!([
        agent("plan", "claude", "anthropic/claude-haiku-5-5"),
        agent("implement", "codex", "openai-codex/gpt-6.2-sol"),
        agent("review", "agy", "google/gemini-mock"),
        // Pi starts Antigravity itself and runs the commands in its own process.
        agent("pinode", "pi", "google/gemini-mock"),
        {"id": "check", "title": "检查", "kind": "command", "run": ["dump"]}
    ]))?;
    let log = lab.path("seen.txt");
    let dirs_log = lab.path("dirs.txt");
    let names: Vec<&str> = REROUTING.split_whitespace().collect();
    // Writes which of the variables this process was given.
    write(
        &lab.path("record.mjs"),
        &format!(
            r#"
            import {{ appendFileSync }} from "node:fs";
            export function record(who) {{
                const got = {names}.filter((name) => process.env[name] !== undefined);
                appendFileSync({log}, `${{who}}:${{got.join(",")}}\n`);
                const dirs = {login}.map((name) => process.env[name] ?? null);
                appendFileSync({dirs_log}, JSON.stringify([who, dirs]) + "\n");
            }}
            "#,
            names = json!(names),
            log = json!(log),
            login = json!(LOGIN_DIRS),
            dirs_log = json!(dirs_log),
        ),
    )?;
    write(
        &lab.path("dump.mjs"),
        r#"import { record } from "./record.mjs"; record(process.argv[2] ?? "command");"#,
    )?;
    let client = lab.path("client.mjs");
    write(
        &client,
        r#"
        import { spawnSync } from "node:child_process";
        import { readFileSync, writeFileSync } from "node:fs";
        import { fileURLToPath } from "node:url";
        import { record } from "./record.mjs";
        const args = process.argv.slice(2);
        const who = args.includes("--print") ? "claude-run"
            : args[0] === "exec" ? "codex-run"
            : args.includes("--dangerously-skip-permissions") ? "agy-run"
            : args.includes("--input-format") ? "pi-agy" : args.slice(0, 2).join(" ");
        record(who);
        const reply = (text) => { console.log(text); process.exit(0); };
        if (args[0] === "auth") reply(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
        if (who === "login status") reply("Logged in using ChatGPT");
        if (who === "login --status") reply("Signed in as fake (Google OAuth).");
        if (args[0] === "--version") reply("1.6.0");
        if (args[0] === "models") reply("gemini-mock");
        if (args[0] === "conversations") process.exit(0);
        if (who === "agy-run") {
            reply(JSON.stringify({event: "result", result: {status: "SUCCESS", structured_output: {note: "ok"}, usage: {}}}));
        }
        if (who === "pi-agy") {
            const done = JSON.parse(readFileSync(0, "utf8")).message.content.includes('"role":"toolResult"');
            const action = done ? {tool: "deliver", arguments: JSON.stringify({note: "ok"})}
                : {tool: "run_command", arguments: JSON.stringify({name: "dump"})};
            reply(JSON.stringify({event: "result", result: {status: "SUCCESS", structured_output: action, usage: {}}}));
        }
        // What the CLI runs in its own terminal.
        spawnSync(process.execPath, [fileURLToPath(new URL("./dump.mjs", import.meta.url)), "terminal"], {stdio: "ignore"});
        if (who === "codex-run") {
            writeFileSync(args[args.indexOf("-o") + 1], JSON.stringify({note: "ok"}));
            console.log(JSON.stringify({type: "turn.completed", usage: {}}));
        } else {
            console.log(JSON.stringify({type: "result", is_error: false, usage: {}, structured_output: {note: "ok"}}));
        }
    "#,
    )?;
    let definition = lab.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_slice(&fs::read(&definition)?)?;
    workflow["commands"]["dump"] = json!(["node", lab.path("dump.mjs")]);

    // What Weft itself inherits for the login variables: its own values, a
    // stand-in of the test's, or nothing. The Windows user folders stay real.
    let movable = &LOGIN_DIRS[..5];
    let inherited_dirs = |present: bool| -> Vec<Option<String>> {
        LOGIN_DIRS
            .iter()
            .map(|name| match movable.contains(name) {
                true => present.then(|| format!("inherited-{name}")),
                false => std::env::var(name).ok(),
            })
            .collect()
    };
    let run = |mut cmd: Command, bypass: bool, dirs: bool| -> Result<()> {
        cmd.env("WEFT_CLAUDE", &client)
            .env("WEFT_CODEX", &client)
            .env("WEFT_AGY", &client);
        for (name, value) in LOGIN_DIRS.iter().zip(inherited_dirs(dirs)) {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
        if bypass {
            cmd.envs(names.iter().map(|name| (name, "inherited")));
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    // Clients must get what Weft inherited; commands what `commands` says.
    let check = |expected: &[&str], dirs: bool, commands: &[Option<String>]| -> Result<()> {
        let seen = fs::read_to_string(&log)?;
        for who in expected {
            assert!(seen.lines().any(|l| l.starts_with(&format!("{who}:"))), "{who} 没有启动\n{seen}");
        }
        let leaked: Vec<&str> = seen.lines().filter(|l| !l.ends_with(':')).collect();
        assert!(leaked.is_empty(), "{leaked:#?}");
        let client = inherited_dirs(dirs);
        let mut moved = Vec::new();
        for line in fs::read_to_string(&dirs_log)?.lines() {
            let (who, got): (String, Vec<Option<String>>) = serde_json::from_str(line)?;
            let wanted = if who == "command" { commands } else { &client };
            if got != wanted {
                moved.push(format!("{who}: {got:?}"));
            }
        }
        assert!(moved.is_empty(), "{moved:#?}");
        fs::remove_file(&log)?;
        fs::remove_file(&dirs_log)?;
        Ok(())
    };
    let sessions = ["claude-run", "codex-run", "agy-run", "pi-agy", "command", "terminal", "auth status", "login status", "login --status"];

    // Inherited from whoever started Weft.
    write(&definition, &workflow.to_string())?;
    run(lab.command(&START), true, true)?;
    check(&sessions, true, &inherited_dirs(true))?;
    for args in [["auth", "status"], ["auth", "models"]] {
        let provider: &[&str] = if args[1] == "models" { &["gemini"] } else { &[] };
        run(lab.command_with(["--json", args[0]], &[&args[1..], provider].concat()), true, true)?;
    }
    check(&["auth status", "login status", "login --status", "models"], true, &[])?;

    // Set by the workflow itself. Windows ignores the case of the names.
    for name in &names {
        workflow["env"][*name] = json!("workflow");
    }
    let own: Vec<Option<String>> = LOGIN_DIRS.iter().map(|name| Some(format!("workflow-{name}"))).collect();
    for (present, lower) in [(true, false), (false, false), (true, cfg!(windows)), (false, cfg!(windows))] {
        let mut workflow = workflow.clone();
        for (name, value) in LOGIN_DIRS.iter().zip(&own) {
            let name = if lower { name.to_lowercase() } else { (*name).to_owned() };
            workflow["env"][name] = json!(value);
        }
        write(&definition, &workflow.to_string())?;
        run(lab.command(&START), false, present)?;
        check(&sessions, present, &own)?;
    }
    Ok(())
}

#[test]
fn a_codex_service_tier_reaches_every_turn_and_a_missing_fast_tier_is_reported() -> Result<()> {
    let gpt = "openai-codex/gpt-6.2-sol";
    let claude = "anthropic/claude-haiku-5-5";
    // The mock treats this one as Codex treats a model without the fast tier.
    let slow = "openai-codex/gpt-no-fast";
    let notice = "该模型不支持快速档，已按普通档运行";
    let lab = Lab::new(json!([
        {"id": "inherit", "title": "继承", "kind": "agent",
            "reads": ["run.requirement"], "gives": {"report": "报告"}},
        {"id": "standard", "title": "普通", "kind": "agent",
            "reads": ["inherit.report"], "gives": {"report": "报告"},
            "agent": {"executor": "auto", "model": gpt, "effort": "low", "service_tier": "standard"}},
        {"id": "follow", "title": "跟随", "kind": "agent",
            "reads": ["standard.report"], "gives": {"report": "报告"},
            "agent": {"executor": "auto", "model": slow, "effort": "low", "service_tier": "follow"}},
        {"id": "unsupported", "title": "无快速档", "kind": "agent",
            "reads": ["follow.report"], "gives": {"report": "报告"},
            "agent": {"executor": "auto", "model": slow, "effort": "low", "service_tier": "fast"}}
    ]))?;
    let workflow = lab.path("workflow");
    let workflow_arg = workflow.to_str().unwrap();
    let file = workflow.join("workflow.json");
    let mut manifest: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    manifest["agent"] =
        json!({"executor": "auto", "model": gpt, "effort": "low", "service_tier": "fast"});
    write(&file, &serde_json::to_string_pretty(&manifest)?)?;

    // Each model turn appends its arguments.
    write(
        &lab.path("codex.mjs"),
        r#"
        import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
        const args = process.argv.slice(2);
        if (args[0] === "login") { console.log("Logged in using ChatGPT"); process.exit(0); }
        appendFileSync(new URL("./turns.jsonl", import.meta.url), JSON.stringify(args) + "\n");
        const schema = JSON.parse(readFileSync(args[args.indexOf("--output-schema") + 1], "utf8"));
        const reply = schema.properties.action
            ? {action: "reply", text: "好", proposal_json: ""} : {report: "OK"};
        const error = (message) =>
            console.log(JSON.stringify({type:"item.completed",item:{id:"e",type:"error",message}}));
        error("Another warning that is not about tiers.");
        if (args[args.indexOf("-m") + 1] === "gpt-no-fast") {
            error("Configured service tier `priority` is not advertised as supported for model `gpt-no-fast` and will be omitted from requests.");
        }
        writeFileSync(args[args.indexOf("-o") + 1], JSON.stringify(reply));
        console.log(JSON.stringify({type:"turn.completed",usage:{input_tokens:1,output_tokens:1}}));
        "#,
    )?;
    write(
        &lab.path("claude.mjs"),
        r#"
        import { readFileSync } from "node:fs";
        const args = process.argv.slice(2);
        if (args[0] === "auth") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        const schema = args[args.indexOf("--json-schema") + 1];
        const reply = schema.includes("proposal_json")
            ? {action: "reply", text: "好", proposal_json: ""} : {report: "OK"};
        console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
        console.log(JSON.stringify({type:"result",is_error:false,structured_output:reply}));
        "#,
    )?;
    let product = lab.path("product");
    let flow = |args: &[&str]| -> Result<std::process::Output> {
        Ok(lab
            .command_with(
                ["--project", product.to_str().unwrap()],
                &[&["--json", "flow"], args].concat(),
            )
            .env("WEFT_CODEX", lab.path("codex.mjs"))
            .env("WEFT_CLAUDE", lab.path("claude.mjs"))
            .output()?)
    };
    let ok = |args: &[&str]| -> Result<Value> {
        let output = flow(args)?;
        ensure!(
            output.status.success(),
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let refused = |args: &[&str]| -> Result<()> {
        let output = flow(args)?;
        let text = String::from_utf8_lossy(&output.stdout);
        ensure!(!output.status.success(), "{args:?} 应该报错\n{text}");
        assert!(text.contains("服务档"), "{args:?}\n{text}");
        Ok(())
    };
    // The tier arguments of each turn since the last look.
    let turns = || -> Result<Vec<Vec<String>>> {
        let log = lab.path("turns.jsonl");
        let text = fs::read_to_string(&log)?;
        fs::remove_file(log)?;
        text.lines()
            .map(|line| {
                let args: Vec<String> = serde_json::from_str(line)?;
                Ok(args
                    .into_iter()
                    .filter(|a| a.starts_with("service_tier") || a.contains("fast_mode"))
                    .collect())
            })
            .collect()
    };
    let fast: &[&str] = &["service_tier=\"priority\"", "features.fast_mode=true"];
    let standard: &[&str] = &["service_tier=\"default\""];
    let follow: &[&str] = &[];

    // A run: the default, a node of its own, following, and a model that lacks fast.
    let started = flow(&START)?;
    let progress = String::from_utf8_lossy(&started.stderr).into_owned();
    ensure!(started.status.success(), "{progress}");
    assert_eq!(turns()?, [fast, standard, follow, fast]);
    assert!(progress.contains(notice), "{progress}");
    for (node, noted) in [("inherit", false), ("follow", false), ("unsupported", true)] {
        let shown = lab.invoke(&["show", "1", node, "--events"], 0)?;
        assert_eq!(shown["steps"][0]["status"], "通过", "{shown}");
        assert_eq!(shown.to_string().contains(notice), noted, "{node}: {shown}");
    }

    // Trials.
    let case = lab.path("case");
    let case = case.to_str().unwrap();
    ok(&["export-case", "1", "inherit", "--out", case])?;
    let report = ok(&["try", "--case", case])?;
    assert_eq!(report["service_tier"], "fast");
    assert_eq!(turns()?, [fast]);
    let report = ok(&["try", "--case", case, "--service-tier", "standard"])?;
    assert_eq!(report["changed"], json!(["service_tier"]));
    assert_eq!(turns()?, [standard]);
    let report = ok(&["try", "--case", case, "--service-tier", "follow"])?;
    assert_eq!(report["service_tier"], Value::Null);
    assert_eq!(turns()?, [follow]);
    let report = ok(&["try", "--case", case, "--model", slow])?;
    assert_eq!(report["notice"], notice);
    assert_eq!(report["trial"]["passed"], true);
    turns()?;
    let report = ok(&["try", "--case", case, "--model", claude])?;
    assert_eq!(report["service_tier"], Value::Null);
    refused(&["try", "--case", case, "--model", claude, "--service-tier", "fast"])?;

    // Conversations follow their node until they are given a tier.
    let chat = |extra: &[&str]| {
        ok(&[&["chat", workflow_arg, "inherit", "--message", "问"], extra].concat())
    };
    let saved = || -> Result<Value> {
        Ok(ok(&["conversations"])?["conversations"][0]["service_tier"].clone())
    };
    chat(&["--model", gpt])?;
    assert_eq!(saved()?, "");
    chat(&["--service-tier", "standard"])?;
    chat(&[])?;
    assert_eq!(saved()?, "standard");
    chat(&["--service-tier", "follow"])?;
    chat(&[])?;
    assert_eq!(turns()?, [fast, standard, standard, follow, follow]);
    let reply = chat(&["--model", slow, "--service-tier", "fast"])?;
    assert!(reply["content"].as_str().unwrap().contains(notice), "{reply}");
    turns()?;
    chat(&["--model", claude])?;
    assert_eq!(saved()?, "");
    refused(&["chat", workflow_arg, "inherit", "--message", "问", "--service-tier", "fast"])?;
    let id = ok(&["conversation", "new", "--model", gpt, "--service-tier", "fast"])?["id"].to_string();
    ok(&["conversation", "send", &id, "--message", "问"])?;
    assert_eq!(turns()?, [fast]);
    let listed = lab.command_with(["--project", product.to_str().unwrap()], &["flow", "conversations"]);
    let listed = { listed }.output()?;
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(listed.contains("服务档 快速（fast）"), "{listed}");
    // Picked before any model, it is dropped by a model that cannot take it.
    let early = ok(&["conversation", "new", "--service-tier", "fast"])?["id"].to_string();
    ok(&["conversation", "send", &early, "--model", claude, "--message", "问"])?;
    assert_eq!(saved()?, "");
    // A saved fast tier does not stand in the way of another provider.
    ok(&["conversation", "send", &id, "--model", claude, "--message", "问"])?;
    refused(&["conversation", "new", "--model", claude, "--service-tier", "standard"])?;
    refused(&["architect", "--model", claude, "--message", "问", "--service-tier", "fast"])?;

    // Editing the definition.
    let node_tier = |node: usize| -> Result<Value> {
        let manifest: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
        Ok(manifest["nodes"][node]["agent"]["service_tier"].clone())
    };
    ok(&["edit", workflow_arg, "inherit", "--service-tier", "standard"])?;
    assert_eq!(node_tier(0)?, "standard");
    let view = ok(&["view", workflow_arg])?;
    assert!(view.to_string().contains(r#""service_tier":"standard""#), "{view}");
    ok(&["edit", workflow_arg, "inherit", "--service-tier", "follow"])?;
    assert_eq!(node_tier(0)?, Value::Null);
    ok(&["edit", workflow_arg, "standard", "--model", claude])?;
    assert_eq!(node_tier(1)?, Value::Null);
    refused(&["edit", workflow_arg, "standard", "--service-tier", "fast"])?;
    refused(&["edit", workflow_arg, "follow", "--service-tier", "turbo"])?;

    // Written by hand, an unsupported tier fails the check before any run.
    let mut manifest: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    manifest["nodes"][1]["agent"]["service_tier"] = json!("fast");
    write(&file, &serde_json::to_string_pretty(&manifest)?)?;
    refused(&["check", workflow_arg, "--product", product.to_str().unwrap()])?;
    Ok(())
}

#[test]
fn a_reply_shows_its_process_and_stopping_it_ends_the_model() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    let claude = lab.path("claude.mjs");
    let pid_file = lab.path("model.pid");
    // Reads a file and then thinks forever, unless asked to carry on.
    write(
        &claude,
        &format!(
            r#"
        import {{ readFileSync, writeFileSync }} from "node:fs";
        if (process.argv[2] === "auth") {{
            console.log(JSON.stringify({{loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}}));
            process.exit(0);
        }}
        const prompt = readFileSync(0, "utf8");
        const say = event => console.log(JSON.stringify(event));
        say({{type:"system",subtype:"init",apiKeySource:"none"}});
        if (prompt.includes('"user":"接着"')) {{
            const told = prompt.includes("用户中途停止了回复") && prompt.includes("读取 README.md");
            say({{type:"result",structured_output:{{action:"reply",text:told ? "知道停过" : "不知道",proposal_json:""}}}});
        }} else {{
            writeFileSync({pid_file:?}, String(process.pid));
            say({{type:"stream_event",event:{{delta:{{type:"text_delta",text:"先读说明。"}}}}}});
            say({{type:"assistant",message:{{content:[{{type:"tool_use",id:"t1",name:"Read",input:{{file_path:"README.md"}}}}]}}}});
            setInterval(() => {{}}, 1000);
        }}
    "#
        ),
    )?;
    let db = weft::flow::Flow::open_in(lab.path("home"))?;
    let scope = weft::flow::Scope::Architect {
        project: lab.path("product"),
    };
    let id = db.create_conversation(&scope, "", None, None, None)?.id;
    let number = id.to_string();
    let send = |text: &str| {
        let mut cmd = lab.command_with(["--project", "product"], &["--json", "flow"]);
        cmd.args(["conversation", "send", &number])
            .args(["--model", "anthropic/claude-haiku-5-5", "--message", text])
            .env("WEFT_CLAUDE", &claude)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    lab.project_flow(&["conversation", "stop", &number], 1)?;
    let child = send("看看这个项目").spawn()?;
    // The process is there to read while the reply is still being written.
    let start = Instant::now();
    loop {
        let messages = db.messages(id)?;
        if messages.first().is_some_and(|m| m.process.len() == 2) {
            break;
        }
        ensure!(start.elapsed() < Duration::from_secs(40), "没有看到过程");
        thread::sleep(Duration::from_millis(50));
    }
    lab.project_flow(&["conversation", "stop", &number], 0)?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout)?["stopped"], true);
    assert!(String::from_utf8_lossy(&output.stderr).contains("读取 README.md"));
    let pid = fs::read_to_string(&pid_file)?;
    let alive = Command::new("node")
        .args(["-e", &format!("process.kill({pid}, 0)")])
        .output()?;
    assert!(!alive.status.success(), "模型进程 {pid} 仍在运行");

    let shown = lab.project_flow(&["messages", "--conversation", &number], 0)?;
    assert_eq!(shown["messages"].as_array().map(Vec::len), Some(1), "{shown}");
    let asked = &shown["messages"][0];
    assert_eq!(asked["stopped"], true);
    assert_eq!(asked["process"][0]["text"], "先读说明。");
    assert_eq!(asked["process"][1]["label"], "读取 README.md");

    let output = send("接着").output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let messages = db.messages(id)?;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].message.content, "知道停过");
    Ok(())
}

/// Plan, implement, and a check that sends the work back until the greeting is
/// there, in a workflow that may revise its own plan.
fn replan_lab(max: u64) -> Result<Lab> {
    let mut work = implement();
    work["reads"] = json!(["run.requirement", "plan.log"]);
    let lab = Lab::new(json!([
        {"id":"plan","title":"方案","kind":"command","run":["version"]},
        work,
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version","has-hello"],
         "on_fail":{"goto":"implement","max":max,"send":["check.log"]}},
    ]))?;
    lab.redefine(|w| w["replan"] = json!(true))?;
    Ok(lab)
}

/// One attempt of the implement node.
fn greet(text: &str) -> [Reply; 2] {
    [
        Reply::Call("write", json!({"path":"greeting.txt","content":text})),
        deliver(),
    ]
}

fn verdict(verdict: &str, evidence: &str, change: Option<&Value>) -> Reply {
    Reply::Call(
        "deliver",
        json!({"verdict":verdict,"reason":"两次都没有写出 hello","evidence":evidence,
            "expected":"检查通过","change":change.map(Value::to_string).unwrap_or_default()}),
    )
}

/// A plan that looks into the failure before fixing it again.
fn add_diagnosis(workflow: &mut Value) {
    let nodes = workflow["nodes"].as_array_mut().unwrap();
    nodes[1]["reads"].as_array_mut().unwrap().push(json!("diagnose.finding"));
    nodes[2]["on_fail"]["goto"] = json!("diagnose");
    nodes.push(json!({"id":"diagnose","title":"取证","kind":"agent","reads":["run.requirement"],
        "gives":{"finding":"失败原因"}}));
}

fn finding() -> Reply {
    Reply::Call("deliver", json!({"finding":"写的不是 hello"}))
}

impl Lab {
    fn redefine(&self, edit: impl FnOnce(&mut Value)) -> Result<()> {
        let file = self.path("workflow/workflow.json");
        let mut workflow: Value = serde_json::from_slice(&fs::read(&file)?)?;
        edit(&mut workflow);
        write(&file, &workflow.to_string())
    }

    fn diagnosis(&self) -> Result<Value> {
        self.proposal(add_diagnosis, json!({"diagnose":"看日志找原因"}))
    }

    /// What the reviews of run 1 and the versions from them look like.
    fn revisions(&self) -> Result<Vec<Value>> {
        let shown = self.invoke(&["versions", "1"], 0)?;
        Ok(shown["revisions"].as_array().context("revisions")?.clone())
    }

    fn asked(&self, index: usize) -> String {
        self.requests.lock().unwrap()[index].to_string()
    }
}

#[test]
fn repeated_failure_makes_the_run_gather_evidence_and_pass() -> Result<()> {
    let lab = replan_lab(3)?;
    let source = fs::read(lab.path("workflow/workflow.json"))?;
    let change = lab.diagnosis()?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([verdict("revise", "check.log", Some(&change)), finding()]);
    lab.script(greet("hello"));
    let run = lab.start(0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert_eq!(run["version"], 2);
    assert_eq!(lab.requests.lock().unwrap().len(), 8);
    // The node that used to get the failure still does, and it counts once.
    let fixed = lab.invoke(&["show", "1", "implement"], 0)?["steps"][2].clone();
    let cause = lab.invoke(&["show", "1", "diagnose"], 0)?["steps"][0]["cause"].clone();
    assert_eq!(fixed["cause"], cause);
    assert!(fixed["inputs"].as_array().unwrap().iter().any(|i| i["name"] == "check.log" && i["feedback"] == true));
    for index in [5, 6] {
        assert!(lab.asked(index).contains("没有通过") && lab.asked(index).contains("has-hello 退出码 1"), "{index}");
    }
    let check = run["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "check").unwrap();
    assert_eq!(check["loops"], json!({"used":2,"allowed":3}));
    // The review's usage is part of the run's.
    let listed = lab.invoke(&["list"], 0)?;
    assert_eq!(listed["runs"][0]["usage"]["input"], 8000);

    let revisions = lab.revisions()?;
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0]["verdict"], "改计划");
    assert_eq!(revisions[0]["source"], "AI");
    assert_eq!(revisions[0]["version"], 2);
    assert_eq!(revisions[0]["outcome"], "通过");
    let text = lab.text(&["versions", "1"])?;
    for part in ["v2（基于 v1） · AI · 改计划 · 起于 check#2", "理由 两次都没有写出 hello", "依据 check.log", "预期 检查通过", "实测 通过", "改动 新增"] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(lab.invoke(&["versions", "1", "2"], 0)?["revision"]["diff"].as_str().unwrap().contains("diagnose"));
    let first = lab.invoke(&["versions", "1", "1"], 0)?;
    assert_eq!(first["definition"]["workflow"]["nodes"].as_array().unwrap().len(), 3);
    let events = lab.invoke(&["show", "1", "check", "--events"], 0)?["events"].to_string();
    assert!(events.contains("review_start") && events.contains("review_end"));

    // The source is untouched and a new run starts from it, with no review.
    assert_eq!(fs::read(lab.path("workflow/workflow.json"))?, source);
    lab.script(greet("hello"));
    let again = lab.start(0)?;
    assert_eq!(again["version"], 1);
    assert_eq!(again["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(lab.invoke(&["versions", "2"], 0)?["revisions"], json!([]));

    // Going back to before the change withdraws it and keeps the history.
    lab.script(greet("hello"));
    let rerun = lab.invoke(&["rerun", "1", "plan"], 0)?;
    assert_eq!(rerun["version"], 1);
    assert_eq!(rerun["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(lab.revisions()?[0]["withdrawn"], true);
    assert!(lab.revisions()?[0]["outcome"].is_null());
    assert_eq!(lab.invoke(&["show", "1", "diagnose"], 0)?["steps"][0]["superseded"], true);
    Ok(())
}

#[test]
fn changes_a_run_may_not_make_are_refused_and_the_plan_goes_on() -> Result<()> {
    let mut work = implement();
    work["reads"] = json!(["run.requirement", "approve.constraints"]);
    let lab = Lab::new(json!([
        {"id":"approve","title":"确认","kind":"human","reads":["run.requirement"]},
        work,
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version","has-hello"],
         "on_fail":{"goto":"implement","max":10,"send":["check.log"]}},
        {"id":"release","title":"取舍","kind":"agent","reads":["implement.changes"],
         "gives":{"decision":{"choices":["做","不做"],"about":"发不发"},"why":"理由"},
         "end":{"when":"decision","is":["不做"],"reason":"why"}},
    ]))?;
    lab.redefine(|w| w["replan"] = json!(true))?;
    let edit = |edit: fn(&mut Vec<Value>), bodies: Value| {
        lab.proposal(|w| edit(w["nodes"].as_array_mut().unwrap()), bodies)
    };
    let refused = [
        // A required step goes.
        (edit(|n| { n.remove(2); }, json!({}))?, "check.log", "不能删除步骤"),
        // The approval no longer binds.
        (edit(|n| n[1]["reads"] = json!(["run.requirement"]), json!({}))?, "check.log", "原有的读取不能减少"),
        (edit(|n| n[2]["on_fail"]["max"] = json!(99), json!({}))?, "check.log", "只能改打回到哪里"),
        (edit(|n| n[1]["reads"] = json!(["run.requirement", "approve.constraints", "ghost.text"]), json!({}))?,
         "check.log", "ghost.text"),
        // A command neither the failed node nor anything before it has used.
        (edit(|n| {
            n[1]["reads"] = json!(["run.requirement", "approve.constraints", "early.log"]);
            n.push(json!({"id":"early","title":"提前","kind":"command","run":["slow"]}));
        }, json!({"early":"提前运行"}))?, "check.log", "不能用命令 slow"),
        // Evidence that is not there.
        (edit(|_| {}, json!({}))?, "ghost.text", "ghost.text"),
        // A step that may finish the run is kept like a check.
        (edit(|_| {}, json!({"release":"一律发布"}))?, "check.log", "只能改打回到哪里"),
        (edit(|n| {
            n[1]["reads"] = json!(["run.requirement", "approve.constraints", "early.why"]);
            n.push(json!({"id":"early","title":"提前","kind":"agent","reads":["run.requirement"],
                "gives":{"decision":{"choices":["不做"],"about":"做不做"},"why":"理由"},
                "end":{"when":"decision","is":["不做"],"reason":"why"}}));
        }, json!({"early":"提前决定"}))?, "check.log", "不能带 end"),
    ];
    assert_eq!(lab.start(3)?["run"]["wait"], "确认");
    lab.script(greet("hi"));
    for (change, evidence, _) in &refused {
        lab.script(greet("hi"));
        // Sent back once, then refused for good.
        lab.script([verdict("revise", evidence, Some(change)), verdict("revise", evidence, Some(change))]);
    }
    lab.script(greet("hello"));
    lab.script([Reply::Call("deliver", json!({"decision":"做","why":"可以发"}))]);
    let run = lab.invoke(&["decide", "1", "pass"], 0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert_eq!(run["version"], 1);
    let revisions = lab.revisions()?;
    assert_eq!(revisions.len(), refused.len());
    for (revision, (_, _, why)) in revisions.iter().zip(&refused) {
        assert_eq!(revision["verdict"], "拒绝", "{revision}");
        assert!(revision["version"].is_null());
        assert!(revision["reason"].as_str().unwrap().contains(why), "{why}: {revision}");
    }
    // The second answer was asked for with the reason the first was refused.
    assert!(lab.asked(5).contains("没有通过校验") && lab.asked(5).contains("不能删除步骤"));
    Ok(())
}

#[test]
fn a_cut_review_and_a_cut_new_step_continue_without_doing_things_twice() -> Result<()> {
    let lab = replan_lab(3)?;
    let change = lab.diagnosis()?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([Reply::Refuse]);
    assert_eq!(lab.start(3)?["run"]["wait"], "中断");
    let todo = lab.invoke(&["todo"], 0)?;
    assert_eq!(todo["items"][0]["review"]["verdict"], "中断", "{todo}");

    // The review is done again, and then the new step is cut short.
    lab.script([verdict("revise", "check.log", Some(&change)), Reply::Refuse]);
    let run = lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(run["run"]["wait"], "中断");
    assert_eq!(run["version"], 2);
    // The failed node has not run again yet.
    assert_eq!(lab.revisions()?[1]["outcome"], "待验证");

    lab.script([finding()]);
    lab.script(greet("hello"));
    let run = lab.invoke(&["resume", "1"], 0)?;
    let verdicts: Vec<_> = lab.revisions()?.iter().map(|r| r["verdict"].clone()).collect();
    assert_eq!(verdicts, ["中断", "改计划"]);
    assert_eq!(run["version"], 2);
    let attempts = |node: &str| -> Result<usize> {
        Ok(lab.invoke(&["show", "1", node], 0)?["steps"].as_array().unwrap().len())
    };
    assert_eq!((attempts("check")?, attempts("implement")?, attempts("diagnose")?), (3, 3, 2));
    Ok(())
}

#[test]
fn a_stopped_review_is_redone_help_waits_and_no_progress_stops_with_evidence() -> Result<()> {
    let lab = replan_lab(3)?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([Reply::Hang]);
    let mut child = lab.command(&START).stdout(Stdio::null()).spawn()?;
    let started = Instant::now();
    while lab.requests.lock().unwrap().len() < 5 {
        ensure!(started.elapsed() < Duration::from_secs(30), "复核没有开始");
        thread::sleep(Duration::from_millis(50));
    }
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["status"], "已停止");

    lab.script([verdict("help", "check.log", None)]);
    let run = lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(run["run"]["wait"], "求助");
    let todo = lab.invoke(&["todo"], 0)?;
    assert_eq!(todo["items"][0]["action"], "处理后 flow resume 1，按当前计划打回");
    assert_eq!(todo["items"][0]["review"]["evidence"][0]["name"], "check.log");

    // Resuming goes straight back: the next request is the fix itself. The
    // failure after it is reviewed anew.
    lab.script(greet("hi"));
    lab.script([verdict("continue", "check.log", None)]);
    lab.script(greet("hi"));
    let run = lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(run["run"]["wait"], "回边用完");
    let verdicts: Vec<_> = lab.revisions()?.iter().map(|r| r["verdict"].clone()).collect();
    assert_eq!(verdicts, ["中断", "求助", "沿用"]);
    let todo = lab.invoke(&["todo"], 0)?;
    assert_eq!(todo["items"][0]["review"]["reason"], "两次都没有写出 hello");
    assert!(todo["items"][0]["review"]["evidence"][0]["path"].is_string());
    Ok(())
}

#[test]
fn a_rerun_withdraws_the_ai_plan_and_keeps_what_the_user_applied() -> Result<()> {
    let lab = replan_lab(3)?;
    let change = lab.diagnosis()?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([verdict("revise", "check.log", Some(&change)), finding()]);
    lab.script(greet("hello"));
    lab.start(0)?;
    lab.script([Reply::Call(
        "propose_workflow",
        lab.proposal(add_diagnosis, json!({"diagnose":"看日志找原因","implement":"用户改过的说明"}))?,
    )]);
    let draft = lab.project_flow(
        &["chat", "workflow", "implement", "--run", "1", "--model", "local/scripted", "--message", "改说明"],
        0,
    )?;
    lab.script(greet("hello"));
    let applied = lab.project_flow(&["apply", &draft["id"].to_string(), "rerun"], 0)?;
    assert_eq!(applied["version"], 3);

    lab.script([finding()]);
    lab.script(greet("hello"));
    let rerun = lab.invoke(&["rerun", "1", "plan"], 0)?;
    assert_eq!(rerun["version"], 3);
    let revisions = lab.revisions()?;
    assert_eq!((&revisions[0]["source"], &revisions[0]["withdrawn"]), (&json!("AI"), &json!(true)));
    assert_eq!((&revisions[1]["source"], &revisions[1]["withdrawn"]), (&json!("用户"), &json!(false)));
    assert_eq!(revisions[1]["parent"], 2);
    Ok(())
}

#[test]
fn what_a_review_changes_in_the_copy_is_put_back() -> Result<()> {
    let lab = replan_lab(2)?;
    lab.redefine(|w| {
        w["agent"] = json!({"executor":"claude","model":"anthropic/claude-haiku-5-5","effort":"high"});
        for node in w["nodes"].as_array_mut().unwrap() {
            if node["kind"] == "agent" {
                node["agent"] = json!({"executor":"pi","model":"local/scripted","effort":"off"});
            }
        }
    })?;
    let claude = lab.path("reviewer.mjs");
    write(
        &claude,
        r#"
        import { readFileSync, writeFileSync, existsSync } from "node:fs";
        import { execFileSync } from "node:child_process";
        const args = process.argv.slice(2);
        if (args[0] === "auth") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        readFileSync(0, "utf8");
        const git = (...a) => execFileSync("git", ["-c","user.name=r","-c","user.email=r@localhost","-c","commit.gpgsign=false", ...a]);
        writeFileSync("greeting.txt", "hello from the reviewer\n");
        writeFileSync("extra.txt", "x\n");
        git("add", "-A");
        git("commit", "-qm", "review");
        writeFileSync("unstaged.txt", "y\n");
        const failed = new URL("failed", import.meta.url);
        if (!existsSync(failed)) {
            writeFileSync(failed, "");
            console.log(JSON.stringify({type:"result", is_error:true, result:"boom"}));
            process.exit(1);
        }
        console.log(JSON.stringify({type:"system", subtype:"init", apiKeySource:"none"}));
        console.log(JSON.stringify({type:"result", is_error:false, stop_reason:"end_turn", total_cost_usd:0,
            usage:{input_tokens:1, output_tokens:1},
            structured_output:{verdict:"continue", reason:"r", evidence:"check.log", expected:"e", change:""}}));
    "#,
    )?;
    let flow = |args: &[&str], code: i32| -> Result<Value> {
        let output = lab.command(args).env("WEFT_CLAUDE", &claude).output()?;
        ensure!(output.status.code() == Some(code), "{}", String::from_utf8_lossy(&output.stdout));
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let copy = lab.path("home/runs/1/product");
    let untouched = || -> Result<()> {
        assert_eq!(fs::read_to_string(copy.join("greeting.txt"))?, "hey");
        assert!(!copy.join("extra.txt").exists() && !copy.join("unstaged.txt").exists());
        assert_eq!(git(&copy, &["rev-parse", "HEAD"])?, git(&lab.path("product"), &["rev-parse", "HEAD"])?);
        assert_eq!(git(&copy, &["diff", "--cached", "--name-only"])?, "");
        Ok(())
    };
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    assert_eq!(flow(&START, 3)?["run"]["wait"], "中断");
    untouched()?;
    // Fixing nothing leaves the check failing until the attempts run out.
    lab.script([deliver()]);
    assert_eq!(flow(&["resume", "1"], 3)?["run"]["wait"], "回边用完");
    untouched()?;
    let events = lab.invoke(&["show", "1", "check", "--events"], 0)?["events"].to_string();
    assert!(events.contains("review_reverted") && events.contains("extra.txt"), "{events}");
    Ok(())
}

#[test]
fn a_new_plan_that_does_not_help_is_reported_as_still_failing() -> Result<()> {
    let lab = replan_lab(3)?;
    let change = lab.diagnosis()?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([verdict("revise", "check.log", Some(&change)), finding()]);
    lab.script(greet("hi"));
    lab.script([verdict("help", "check.log", None)]);
    assert_eq!(lab.start(3)?["run"]["wait"], "求助");
    let revisions = lab.revisions()?;
    assert_eq!(revisions[0]["outcome"], "仍不通过");
    // A look that changed nothing has nothing to verify.
    assert!(revisions[1]["outcome"].is_null());
    Ok(())
}

#[test]
fn a_new_plan_may_not_change_the_order_old_steps_run_in() -> Result<()> {
    // Publishing waits for the check only because it is written after it.
    let mut work = implement();
    work["reads"] = json!(["run.requirement"]);
    let lab = Lab::new(json!([
        work,
        {"id":"summary","title":"总结","kind":"agent","reads":["implement.changes"],"gives":{"text":"总结"}},
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes","summary.text"],
         "run":["version","has-hello"],"on_fail":{"goto":"implement","max":3,"send":["check.log"]}},
        {"id":"ship","title":"发布","kind":"command","reads":["implement.changes"],"run":["version"]},
    ]))?;
    lab.redefine(|w| w["replan"] = json!(true))?;
    let swapped = lab.proposal(|w| w["nodes"].as_array_mut().unwrap().swap(2, 3), json!({}))?;
    let waiting = lab.proposal(
        |w| w["nodes"][1]["reads"] = json!(["implement.changes", "ship.log"]),
        json!({}),
    )?;
    let summary = || Reply::Call("deliver", json!({"text":"改了问候"}));
    let attempt = |text: &str| {
        lab.script(greet(text));
        lab.script([summary()]);
    };
    attempt("hi");
    attempt("hey");
    lab.script([verdict("revise", "check.log", Some(&swapped)), verdict("revise", "check.log", Some(&waiting))]);
    attempt("hello");
    let run = lab.start(0)?;
    assert_eq!(run["version"], 1);
    let revisions = lab.revisions()?;
    assert_eq!(revisions[0]["verdict"], "拒绝");
    for why in [lab.asked(7), revisions[0]["reason"].to_string()] {
        assert!(why.contains("执行顺序不能变"), "{why}");
    }
    // Publishing ran once, after the check had passed.
    assert_eq!(lab.invoke(&["show", "1", "ship"], 0)?["steps"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn a_killed_review_is_put_back_as_it_began_and_what_it_found_is_kept() -> Result<()> {
    let lab = replan_lab(3)?;
    let copy = lab.path("home/runs/1/product");
    let asked = |count: usize| -> Result<()> {
        let started = Instant::now();
        while lab.requests.lock().unwrap().len() < count {
            ensure!(started.elapsed() < Duration::from_secs(30), "复核没有开始");
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    };
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([Reply::Hang]);
    let mut child = lab.command(&START).stdout(Stdio::null()).spawn()?;
    asked(5)?;
    lab.invoke(&["stop", "1"], 0)?;
    child.wait()?;

    // The user works in the copy while the run is stopped.
    write(&copy.join("user.txt"), "mine\n")?;
    git(&copy, &["add", "user.txt"])?;
    git(&copy, &["-c","user.name=u","-c","user.email=u@localhost","-c","commit.gpgsign=false","commit","-qm","user work"])?;
    let committed = git(&copy, &["rev-parse", "HEAD"])?;
    lab.script([Reply::Hang]);
    let mut child = lab.command(&["resume", "1"]).stdout(Stdio::null()).spawn()?;
    asked(6)?;
    child.kill()?;
    child.wait()?;
    write(&copy.join("later.txt"), "after the kill\n")?;

    lab.script([verdict("help", "check.log", None)]);
    lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(git(&copy, &["rev-parse", "HEAD"])?, committed);
    assert_eq!(fs::read_to_string(copy.join("user.txt"))?, "mine\n");
    assert!(!copy.join("later.txt").exists());
    let events = lab.invoke(&["show", "1", "check", "--events"], 0)?["events"].clone();
    let found = events.as_array().unwrap().iter().find(|e| e["kind"] == "review_reverted").context("没有还原记录")?;
    let found = found["payload"]["ref"].as_str().context("ref")?;
    assert_eq!(git(&copy, &["show", &format!("{found}:later.txt")])?, "after the kill");
    assert_eq!(git(&copy, &["rev-parse", &format!("{found}-head")])?, committed);
    git(&copy, &["rev-parse", "--verify", &format!("{found}-index")])?;
    Ok(())
}

fn picture_file(path: &Path) -> Result<Vec<u8>> {
    image::RgbImage::from_pixel(8, 6, image::Rgb([20, 120, 220])).save(path)?;
    Ok(fs::read(path)?)
}

#[test]
fn pictures_reach_the_next_agent_as_the_same_file_and_never_as_text() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"shot","title":"截图","kind":"command","run":["shot"],
         "gives":{"screen":{"image":"本轮截图"}}},
        {"id":"draw","title":"作图","kind":"agent","reads":["shot.screen"],
         "gives":{"target":{"image":"目标图"},"reference":{"image":"参考图"}}},
        {"id":"look","title":"看图","kind":"agent",
         "reads":["shot.screen","draw.target","draw.reference"],"gives":{"seen":"看到什么"}},
    ]))?;
    lab.redefine(|w| {
        w["commands"]["shot"] = json!(["node", "-e",
            "require('fs').copyFileSync('../../../../screen.png', process.argv[1])",
            "{shot.screen}"]);
    })?;
    let screen = picture_file(&lab.path("screen.png"))?;
    let target = picture_file(&lab.path("target.jpg"))?;
    let reference = picture_file(&lab.path("reference.webp"))?;
    lab.script([
        // Outside the product copy, once absolute and once relative to it.
        Reply::Call("deliver", json!({"target": lab.path("target.jpg"),
            "reference": "../../../../reference.webp"})),
        Reply::Call("deliver", json!({"seen": "蓝色"})),
    ]);
    lab.start(0)?;

    let output = |node: &str, name: &str| -> Result<Value> {
        let shown = lab.invoke(&["show", "1", node], 0)?;
        shown["steps"][0]["outputs"]
            .as_array()
            .context("outputs")?
            .iter()
            .find(|o| o["name"] == name)
            .cloned()
            .context("没有产出")
    };
    let given = [
        (output("shot", "screen")?, "image/png", "screen.png", &screen),
        (output("draw", "target")?, "image/jpeg", "target.jpg", &target),
        (output("draw", "reference")?, "image/webp", "reference.webp", &reference),
    ];
    let received = lab.invoke(&["show", "1", "look"], 0)?;
    let asked = lab.requests.lock().unwrap()[1]["messages"].to_string();
    for (index, (output, mime, file, bytes)) in given.iter().enumerate() {
        assert_eq!(output["image"], *mime);
        assert!(output.get("text").is_none(), "{output}");
        let path = output["path"].as_str().context("path")?;
        assert!(path.ends_with(file), "{path}");
        assert_eq!(fs::read(path)?, **bytes);
        let input = &received["steps"][0]["inputs"][index];
        assert_eq!(input["path"], output["path"]);
        assert_eq!(input["fingerprint"], output["fingerprint"]);
        assert_eq!(input["image"], *mime);
        assert!(asked.contains(&format!("（图片，{mime}。")), "{asked}");
    }
    assert!(!asked.contains("IHDR") && !asked.contains("JFIF") && !asked.contains('\u{fffd}'));
    let listed = lab.text(&["show", "1", "shot"])?;
    assert!(listed.contains("图片 image/png") && !listed.contains("IHDR"), "{listed}");

    // A conversation about the node is told of the pictures the same way.
    lab.script([Reply::Call("reply", json!({"text": "看到了"}))]);
    lab.project_flow(
        &["chat", "workflow", "look", "--run", "1", "--message", "看了什么",
          "--model", "local/scripted"],
        0,
    )?;
    let asked = lab.requests.lock().unwrap().last().unwrap().to_string();
    assert!(asked.contains("图片（image/png）") && !asked.contains("IHDR"), "{asked}");

    // A trial takes the pictures along and judges what is delivered.
    lab.invoke(&["export-case", "1", "look", "--out", "case"], 0)?;
    for name in ["0-shot.screen.png", "1-draw.target.jpg", "2-draw.reference.webp"] {
        assert!(lab.path("case/inputs").join(name).is_file(), "{name}");
    }
    lab.invoke(&["export-case", "1", "draw", "--out", "drawing"], 0)?;
    assert!(lab.path("drawing/baseline/target.jpg").is_file());
    lab.script([Reply::Call("deliver", json!({"target": lab.path("target.jpg"),
        "reference": "none.png"}))]);
    let report = lab.invoke(&["try", "--case", "drawing"], 0)?;
    assert_eq!(report["trial"]["status"], "不通过", "{report}");
    assert!(report["trial"]["reason"].as_str().unwrap().starts_with("产出 reference：图片文件不存在"));
    assert!(report["trial"]["outputs"]["target"].as_str().unwrap().starts_with("图片 image/jpeg"));
    assert!(report["baseline"]["outputs"]["target"].as_str().unwrap().starts_with("图片 image/jpeg"));
    Ok(())
}

#[test]
fn a_missing_or_wrong_picture_says_why() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"shot","title":"截图","kind":"command","run":["shot"],
         "gives":{"screen":{"image":"本轮截图"}}},
    ]))?;
    lab.redefine(|w| {
        w["commands"]["shot"] = json!(["node", "-e", r#"
            const fs = require('fs'), lab = '../../../../';
            const mode = fs.readFileSync(lab + 'mode.txt', 'utf8');
            if (mode === 'text') fs.writeFileSync(process.argv[1], 'not a picture');
            if (mode === 'half') fs.copyFileSync(lab + 'screen.png', process.argv[1]);
            process.exit(mode === 'fail' || mode === 'half' ? 1 : 0);
        "#, "{shot.screen}"]);
    })?;
    picture_file(&lab.path("screen.png"))?;
    let latest = |mode: &str| -> Result<(Value, bool)> {
        write(&lab.path("mode.txt"), mode)?;
        let run = lab.start(3)?;
        let id = run["run"]["id"].to_string();
        let step = lab.invoke(&["show", &id, "shot"], 0)?["steps"][0].clone();
        let kept = step["outputs"].as_array().unwrap().iter().any(|o| o["name"] == "screen");
        Ok((step, kept))
    };
    // Passing without the picture means nothing was tested.
    for (mode, why) in [("none", "图片文件不存在"), ("text", "不是 PNG、JPEG 或 WebP 图片")] {
        let (step, kept) = latest(mode)?;
        assert_eq!(step["status"], "中断");
        let reason = step["reason"].as_str().unwrap();
        assert!(reason.starts_with("产出 screen 没测成") && reason.contains(why), "{reason}");
        assert!(!kept);
    }
    // A failing command owes nothing, and what it wrote is still kept.
    for (mode, written) in [("fail", false), ("half", true)] {
        let (step, kept) = latest(mode)?;
        assert_eq!(step["status"], "不通过");
        assert_eq!(step["reason"], "shot 退出码 1");
        assert_eq!(kept, written);
    }

    let lab = Lab::new(json!([
        {"id":"draw","title":"作图","kind":"agent","reads":["run.requirement"],
         "gives":{"note":"说明","art":{"image":"画"}}},
    ]))?;
    write(&lab.path("note.png"), "text")?;
    for (run, given, why) in [
        ("1", "gone.png".to_owned(), "图片文件不存在"),
        ("2", lab.path("note.png").display().to_string(), "不是 PNG、JPEG 或 WebP 图片"),
        ("3", String::new(), "没有填图片路径"),
    ] {
        lab.script([Reply::Call("deliver", json!({"note": "画好了", "art": given}))]);
        lab.start(3)?;
        let step = lab.invoke(&["show", run, "draw"], 0)?["steps"][0].clone();
        assert_eq!(step["status"], "不通过");
        let reason = step["reason"].as_str().unwrap();
        assert!(reason.starts_with("产出 art：") && reason.contains(why), "{reason}");
        assert_eq!(step["outputs"][0]["name"], "note");
        assert_eq!(step["outputs"].as_array().unwrap().len(), 1);
    }
    Ok(())
}

/// A file as Git left it, whatever line endings it was checked out with.
fn checked_out(file: &Path) -> Result<String> {
    Ok(fs::read_to_string(file)?.replace("\r\n", "\n"))
}

/// A check that hands over the next number in `scores.txt` and passes from
/// `pass` on, sending the work back otherwise.
fn scored_check(max: u64, pass: &str, keep_best: Option<&str>) -> Value {
    let mut back = json!({"goto":"implement","max":max});
    if let Some(better) = keep_best {
        back["keep_best"] = json!({"by":"score","better":better});
    }
    json!({"id":"check","title":"检查","kind":"command","reads":["implement.changes"],
        "run":[format!("score{pass}")],"gives":{"score":{"number":"画面分"}},"on_fail":back})
}

/// The command `score<pass>`: `-` writes nothing and fails, `?` writes nothing
/// and passes.
fn define_score(lab: &Lab, pass: &str, passes: &str) -> Result<()> {
    let script = format!(
        r#"
        const fs = require('fs'), file = '../../../../scores.txt';
        const [value, ...rest] = fs.readFileSync(file, 'utf8').split(' ');
        fs.writeFileSync(file, rest.join(' '));
        if (value === '!') process.exit(75);
        if (value === '-') process.exit(1);
        if (value === '?') process.exit(0);
        fs.writeFileSync(process.argv[1], value + '\n');
        process.exit(Number(value) {passes} ? 0 : 1);
        "#
    );
    lab.redefine(|w| {
        w["commands"][format!("score{pass}")] = json!(["node", "-e", script, "{check.score}"]);
        w["commands"]["stage"] = json!(["git", "add", "-A"]);
        w["commands"]["commit"] = json!(["git", "-c", "user.name=Weft", "-c",
            "user.email=weft@localhost", "-c", "commit.gpgsign=false", "commit", "-m", "round"]);
    })
}

fn writes(file: &str, text: &str) -> Reply {
    Reply::Call("write", json!({"path":file,"content":text}))
}

fn runs(name: &str) -> Reply {
    Reply::Call("run_command", json!({"name":name}))
}

#[test]
fn a_round_that_scores_worse_is_undone_and_the_best_one_stays() -> Result<()> {
    let mut work = implement();
    work["commands"] = json!(["stage", "commit"]);
    let lab = Lab::new(json!([work, scored_check(2, "90", Some("higher"))]))?;
    define_score(&lab, "90", ">= 90")?;
    let copy = lab.path("home/runs/1/product");
    let greeting = || checked_out(&copy.join("greeting.txt"));
    let state = || -> Result<(String, String)> {
        Ok((git(&copy, &["rev-parse", "HEAD"])?, git(&copy, &["status", "--porcelain"])?))
    };
    let check = || -> Result<Value> {
        let steps = lab.invoke(&["show", "1", "check"], 0)?["steps"].clone();
        Ok(steps.as_array().context("steps")?.last().context("step")?.clone())
    };

    write(&lab.path("scores.txt"), "50 70 60")?;
    lab.script([writes("greeting.txt", "first\n"), deliver()]);
    lab.script([writes("greeting.txt", "second\n"), runs("stage"), deliver()]);
    // The third round commits, stages and leaves a file loose.
    lab.script([
        writes("greeting.txt", "third\n"),
        writes("committed.txt", "c"),
        runs("stage"),
        runs("commit"),
        writes("staged.txt", "s"),
        runs("stage"),
        writes("loose.txt", "l"),
        deliver(),
    ]);
    let run = lab.start(3)?;
    let base = run["run"]["base"].as_str().context("base")?.to_owned();
    assert_eq!(run["run"]["wait"], "回边用完");
    // Out of attempts, the copy holds the second round.
    assert_eq!(greeting()?, "second\n");
    assert_eq!(state()?, (base.clone(), "M  greeting.txt".to_owned()));
    for gone in ["committed.txt", "staged.txt", "loose.txt"] {
        assert!(!copy.join(gone).exists(), "{gone}");
    }
    let third = check()?;
    let reason = third["reason"].as_str().context("reason")?;
    assert_eq!(reason, "score90 退出码 1；画面分 60，差于第 2 次的 70，代码已还原到第 2 次开始前");
    assert_eq!(third["outputs"].as_array().context("outputs")?.len(), 2);
    let events = lab.invoke(&["show", "1", "check", "--events"], 0)?["events"].to_string();
    assert!(events.contains("restored") && !events.contains("unexpected_changes"), "{events}");
    assert!(lab.text(&["show", "1"])?.contains("代码已还原到第 2 次开始前"));

    // The work goes on from there, told what became of the last round. An
    // equal score is kept.
    write(&lab.path("scores.txt"), "70")?;
    let asked = lab.requests.lock().unwrap().len();
    lab.script([writes("fourth.txt", "4"), deliver()]);
    lab.invoke(&["resume", "1", "--more", "1"], 3)?;
    let told = lab.asked(asked);
    assert!(
        told.contains("上次通过之后历轮画面分（越高越好）：第 1 次 50、第 2 次 70、第 3 次 60。")
            && told.contains("当前目录是第 2 次“检查”开始前的代码；下面的材料来自被撤掉的第 3 次。"),
        "{told}"
    );
    assert_eq!(check()?["reason"], "score90 退出码 1");
    assert_eq!(greeting()?, "second\n");
    assert!(copy.join("fourth.txt").exists());

    // Of equal rounds the latest is the one gone back to.
    write(&lab.path("scores.txt"), "65")?;
    lab.script([writes("greeting.txt", "fifth\n"), deliver()]);
    lab.invoke(&["resume", "1", "--more", "1"], 3)?;
    assert!(check()?["reason"].as_str().context("reason")?.contains("第 4 次开始前"));
    assert_eq!(greeting()?, "second\n");
    assert!(copy.join("fourth.txt").exists());
    assert_eq!(state()?.0, base);

    // Rerunning the undone check measures that round's code again.
    write(&lab.path("scores.txt"), "95")?;
    let run = lab.invoke(&["rerun", "1", "check"], 0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert_eq!(greeting()?, "fifth\n");
    Ok(())
}

#[test]
fn lower_scores_missing_ones_and_no_keep_best() -> Result<()> {
    // Lower is better: the third round is undone.
    let lab = Lab::new(json!([implement(), scored_check(5, "10", Some("lower"))]))?;
    define_score(&lab, "10", "<= 10")?;
    let greeting = || checked_out(&lab.path("home/runs/1/product/greeting.txt"));
    let rounds = |names: &[&str]| {
        for name in names {
            lab.script([writes("greeting.txt", name), deliver()]);
        }
    };
    write(&lab.path("scores.txt"), "50 30 40 - ?")?;
    rounds(&["a", "b", "c", "d", "e"]);
    let run = lab.start(3)?;
    // The last round passed without a score, so nothing was tested.
    assert_eq!(run["run"]["wait"], "中断");
    let steps = lab.invoke(&["show", "1", "check"], 0)?["steps"].clone();
    assert!(steps[2]["reason"].as_str().context("reason")?.contains("差于第 2 次的 30"));
    // Failing without one goes back and leaves the code alone.
    assert_eq!(steps[3]["reason"], "score10 退出码 1");
    let why = steps[4]["reason"].as_str().context("reason")?;
    assert!(why.starts_with("产出 score 没测成") && why.contains("没有写出数值文件"), "{why}");
    assert_eq!(greeting()?, "e");

    // Editing the line from the command line keeps what its flags do not say.
    ensure!(lab
        .command_with(["flow", "node"], &["on-fail", "workflow", "check", "--goto", "implement", "--max", "7"])
        .status()?
        .success());
    let saved: Value = serde_json::from_slice(&fs::read(lab.path("workflow/workflow.json"))?)?;
    assert_eq!(saved["nodes"][1]["on_fail"]["keep_best"], json!({"by":"score","better":"lower"}));

    // Without keep_best a worse round stays, and is told as before.
    let lab = Lab::new(json!([implement(), scored_check(2, "90", None)]))?;
    define_score(&lab, "90", ">= 90")?;
    write(&lab.path("scores.txt"), "70 50 95")?;
    for name in ["a", "b", "c"] {
        lab.script([writes("greeting.txt", name), deliver()]);
    }
    lab.start(0)?;
    let told = lab.asked(4);
    assert!(
        told.contains("“检查”没有通过：score90 退出码 1。当前目录保留着已有的改动，在其上修正。")
            && !told.contains("历轮"),
        "{told}"
    );
    Ok(())
}

#[test]
fn rounds_before_the_last_pass_are_not_gone_back_to() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        scored_check(3, "80", Some("higher")),
        {"id":"review","title":"验收","kind":"agent","reads":["check.score"],
         "gives":{"verdict":{"choices":["pass","fail"],"about":"结论"}},"pass":{"verdict":"pass"},
         "on_fail":{"goto":"implement","max":1}},
    ]))?;
    define_score(&lab, "80", ">= 80")?;
    let verdict = |v: &str| Reply::Call("deliver", json!({"verdict": v}));
    write(&lab.path("scores.txt"), "85 60 50 90")?;
    lab.script([writes("greeting.txt", "passed\n"), deliver(), verdict("fail")]);
    lab.script([writes("greeting.txt", "reworked\n"), deliver()]);
    lab.script([writes("greeting.txt", "worse\n"), deliver()]);
    lab.script([writes("extra.txt", "x"), deliver(), verdict("pass")]);
    lab.start(0)?;
    let steps = lab.invoke(&["show", "1", "check"], 0)?["steps"].clone();
    // 60 is worse than the 85 that passed, and is kept all the same.
    assert_eq!(steps[1]["reason"], "score80 退出码 1");
    assert!(steps[2]["reason"].as_str().context("reason")?.contains("差于第 2 次的 60"));
    // The round after that one builds on the reworked code.
    let copy = lab.path("home/runs/1/product");
    assert_eq!(checked_out(&copy.join("greeting.txt"))?, "reworked\n");
    let told = lab.asked(7);
    assert!(told.contains("第 2 次 60、第 3 次 50。") && !told.contains("第 1 次 85"), "{told}");
    Ok(())
}

#[test]
fn a_review_of_the_plan_cannot_touch_how_rounds_are_kept() -> Result<()> {
    let lab = replan_lab(3)?;
    lab.redefine(|w| {
        w["commands"]["score"] = json!(["node", "-e",
            "require('fs').writeFileSync(process.argv[1], '1')", "{check.score}"]);
        let check = &mut w["nodes"][2];
        check["run"] = json!(["score", "has-hello"]);
        check["gives"] = json!({"score":{"number":"分"}});
        check["on_fail"]["keep_best"] = json!({"by":"score"});
    })?;
    let change = lab.proposal(
        |w| {
            w["nodes"][2]["on_fail"].as_object_mut().unwrap().remove("keep_best");
        },
        json!({}),
    )?;
    lab.script(greet("hi"));
    lab.script(greet("hey"));
    lab.script([
        verdict("revise", "check.log", Some(&change)),
        verdict("revise", "check.log", Some(&change)),
    ]);
    lab.script(greet("hello"));
    lab.start(0)?;
    let revisions = lab.revisions()?;
    assert_eq!(revisions[0]["verdict"], "拒绝", "{revisions:?}");
    assert!(revisions[0]["reason"].as_str().context("reason")?.contains("只能改打回到哪里和带回什么"));
    Ok(())
}

/// Open the way another program may hold a file: others may read it, and
/// neither write nor delete it.
#[cfg(windows)]
fn hold(file: &Path) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    Ok(fs::OpenOptions::new().read(true).share_mode(1).open(file)?)
}

/// The first round scores 70 and the second, which also commits, 60; its check
/// is cut short first, so that a file can be held before it restores.
#[cfg(windows)]
fn held_rounds(lab: &Lab) -> Result<()> {
    define_score(lab, "90", ">= 90")?;
    lab.redefine(|w| {
        w["commands"]["remove"] = json!(["node", "-e", "require('fs').rmSync('gone.txt')"]);
    })?;
    write(&lab.path("scores.txt"), "70 ! 60")?;
    lab.script([writes("aa.txt", "one\n"), writes("gone.txt", "g"), writes("zz.txt", "one\n"), deliver()]);
    lab.script([
        writes("aa.txt", "two\n"),
        writes("zz.txt", "two\n"),
        writes("new.txt", "n"),
        runs("remove"),
        runs("stage"),
        runs("commit"),
        deliver(),
    ]);
    assert_eq!(lab.start(3)?["run"]["wait"], "中断");
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_held_file_leaves_the_copy_as_it_was_and_it_goes_on_once_free() -> Result<()> {
    // One to be written back, and one only to be deleted, which Git merely
    // warns about.
    for held in ["zz.txt", "new.txt"] {
        let mut work = implement();
        work["commands"] = json!(["remove", "stage", "commit"]);
        let lab = Lab::new(json!([work, scored_check(1, "90", Some("higher"))]))?;
        held_rounds(&lab)?;
        let copy = lab.path("home/runs/1/product");
        let state = || -> Result<(String, String)> {
            Ok((git(&copy, &["rev-parse", "HEAD"])?, git(&copy, &["status", "--porcelain"])?))
        };
        let second = state()?;
        let check = || -> Result<Value> {
            let steps = lab.invoke(&["show", "1", "check"], 0)?["steps"].clone();
            Ok(steps.as_array().context("steps")?.last().context("step")?.clone())
        };

        let handle = hold(&copy.join(held))?;
        let run = lab.invoke(&["resume", "1"], 3)?;
        assert_eq!(run["run"]["wait"], "中断");
        let failed = check()?;
        let reason = failed["reason"].as_str().context("reason")?;
        assert!(
            reason.starts_with("还原到最好的一轮失败") && reason.contains(held)
                && !reason.contains("混合") && !reason.contains("代码已还原"),
            "{reason}"
        );
        // Nothing of the first round stays behind.
        assert_eq!(state()?, second, "{held}");
        assert!(!copy.join("gone.txt").exists() && copy.join("new.txt").exists());
        assert_eq!(checked_out(&copy.join("aa.txt"))?, "two\n");
        drop(handle);

        write(&lab.path("scores.txt"), "60")?;
        lab.invoke(&["resume", "1"], 3)?;
        assert!(check()?["reason"].as_str().context("reason")?.contains("代码已还原到第 1 次开始前"));
        assert!(copy.join("gone.txt").exists() && !copy.join("new.txt").exists());
        assert_eq!(checked_out(&copy.join("zz.txt"))?, "one\n");
        write(&lab.path("scores.txt"), "95")?;
        assert_eq!(lab.invoke(&["rerun", "1", "check"], 0)?["run"]["status"], "完成");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_copy_left_mixed_is_restored_before_anything_runs_on_it() -> Result<()> {
    let mut work = implement();
    work["commands"] = json!(["remove", "stage", "commit"]);
    let lab = Lab::new(json!([work, scored_check(1, "90", Some("higher"))]))?;
    // `aa.txt` can be written back once while `armed` is there, so that taking
    // the failed restore back fails as well.
    let product = lab.path("product");
    let (armed, once) = (lab.path("armed"), lab.path("once"));
    write(
        &lab.path("smudge.js"),
        &format!(
            r#"const fs = require('fs'), armed = {armed}, once = {once};
            if (fs.existsSync(armed)) {{
                if (fs.existsSync(once)) process.exit(1);
                fs.writeFileSync(once, '');
            }}
            process.stdin.pipe(process.stdout);"#,
            armed = json!(armed),
            once = json!(once),
        ),
    )?;
    let smudge = format!("node \"{}\"", lab.path("smudge.js").display()).replace('\\', "/");
    git(&product, &["config", "filter.once.smudge", &smudge])?;
    git(&product, &["config", "filter.once.clean", "cat"])?;
    git(&product, &["config", "filter.once.required", "true"])?;
    write(&product.join(".gitattributes"), "aa.txt filter=once\n")?;
    git(&product, &["add", "-A"])?;
    git(&product, &["-c", "user.name=Weft", "-c", "user.email=weft@localhost",
        "-c", "commit.gpgsign=false", "commit", "-m", "filtered"])?;
    held_rounds(&lab)?;
    let copy = lab.path("home/runs/1/product");

    let handle = hold(&copy.join("zz.txt"))?;
    write(&armed, "")?;
    lab.invoke(&["resume", "1"], 3)?;
    let steps = lab.invoke(&["show", "1", "check"], 0)?["steps"].clone();
    let reason = steps.as_array().context("steps")?.last().context("step")?["reason"].clone();
    assert!(reason.as_str().context("reason")?.contains("新旧混合"), "{reason}");
    // Neither goes on over the mixed copy, and no score is taken.
    write(&lab.path("scores.txt"), "95")?;
    for args in [&["resume", "1"][..], &["rerun", "1", "check"]] {
        let error = lab.invoke(args, 1)?;
        assert!(error["error"].as_str().context("error")?.contains("还没能还原"), "{error}");
    }
    assert_eq!(fs::read_to_string(lab.path("scores.txt"))?, "95");

    drop(handle);
    fs::remove_file(&armed)?;
    write(&lab.path("scores.txt"), "60")?;
    lab.invoke(&["resume", "1"], 3)?;
    let events = lab.invoke(&["show", "1", "check", "--events"], 0)?["events"].to_string();
    assert!(events.contains("mended"), "{events}");
    assert_eq!(checked_out(&copy.join("aa.txt"))?, "one\n");
    assert!(copy.join("gone.txt").exists() && !copy.join("new.txt").exists());
    write(&lab.path("scores.txt"), "95")?;
    assert_eq!(lab.invoke(&["rerun", "1", "check"], 0)?["run"]["status"], "完成");
    Ok(())
}
