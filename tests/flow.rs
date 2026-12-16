//! Runs workflows through the command line with the real Pi. The model is a
//! scripted server on this machine, so nothing here needs a login or network.

use anyhow::{Context, Result, ensure};
use pinode::project::{self, git};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};
use tempfile::TempDir;

/// What the model does when asked next.
enum Reply {
    Call(&'static str, Value),
    /// The same, paid for with extra usage.
    Extra(&'static str, Value),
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
        git(&dir.join("product"), &["init"])?;
        project::snapshot(&dir.join("product"))?;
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pinode-cli"));
        cmd.args(["--json", "flow"])
            .args(args)
            .current_dir(self.root.path())
            .env("PINODE_FLOW_HOME", self.path("home"))
            .env("PI_CODING_AGENT_DIR", self.path("profile"));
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

    fn start(&self, code: i32) -> Result<Value> {
        let args = ["start", "workflow", "--product", "product"];
        self.invoke(
            &[&args[..], &["--requirement", "requirement.md"]].concat(),
            code,
        )
    }
}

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
                Some(Reply::Call(tool, input)) => stream_call(tool, input, ""),
                Some(Reply::Extra(tool, input)) => stream_call(
                    tool,
                    input,
                    "anthropic-ratelimit-unified-overage-in-use: true\r\n",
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

fn stream_call(tool: &str, input: Value, headers: &str) -> String {
    let events = [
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
fn model_errors_and_extra_usage_interrupt_the_run() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    lab.script([Reply::Refuse]);
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "中断");
    let reason = run["nodes"][0]["latest"]["reason"].as_str().unwrap();
    assert!(reason.contains("scripted refusal"), "{reason}");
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
    Ok(())
}
