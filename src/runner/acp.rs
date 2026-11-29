use super::{Pipe, Route, command, data_dir};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    time::Duration,
};

pub struct Permission {
    pub title: String,
    pub details: String,
    pub options: Vec<(String, String)>,
    pub decision: Sender<Option<String>>,
}
pub enum Event {
    Text(String),
    Permission(Permission),
}

pub(super) fn google_command() -> Result<Command> {
    let local = data_dir()?.join("runtime/antigravity/antigravity.exe");
    let mut cmd = if local.is_file() {
        command(local)
    } else {
        command("agy")
    };
    let profile = data_dir()?.join("google-account");
    fs::create_dir_all(&profile)?;
    cmd.arg("acp")
        .arg("--gemini-dir")
        .arg(profile)
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("GOOGLE_GENAI_USE_VERTEXAI");
    Ok(cmd)
}
pub(super) fn run(
    route: Route,
    dir: &Path,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    log: &Sender<String>,
    ui: &Sender<Event>,
) -> Result<String> {
    let cmd = if route == Route::Antigravity {
        google_command()?
    } else {
        let path =
            data_dir()?.join("runtime/node_modules/@agentclientprotocol/codex-acp/dist/index.js");
        let mut cmd = if path.is_file() {
            let mut node = command("node");
            node.arg(path);
            node
        } else {
            command("codex-acp")
        };
        let codex = super::codex_command();
        if Path::new(codex.get_program()).is_absolute() {
            cmd.env("CODEX_PATH", codex.get_program());
        }
        cmd.env("MODEL_PROVIDER", "openai")
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_API_KEY");
        cmd
    };
    session(cmd, dir, prompt, cancel, log, ui).with_context(|| route.name())
}

fn request(io: &mut Pipe, id: i64, method: &str, params: Value) -> Result<()> {
    io.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
}
fn response(msg: &Value) -> Result<&Value> {
    if let Some(e) = msg.get("error") {
        if e["code"] == -32000 {
            bail!("需要登录。请从任务的「打开官方登录」完成登录，再从父节点重试。")
        }
        bail!(
            "ACP {} · {}",
            e["code"],
            e["message"].as_str().unwrap_or("请求失败")
        )
    }
    msg.get("result").context("ACP 响应缺少 result")
}
fn unsupported(io: &mut Pipe, msg: &Value) -> Result<()> {
    if msg.get("method").is_some() && msg.get("id").is_some() {
        io.send(json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"Unsupported client method"}}))?;
    }
    Ok(())
}
fn wait_response(io: &mut Pipe, id: i64) -> Result<Value> {
    loop {
        let msg = io.next()?;
        if msg.get("method").is_none() && msg["id"] == id {
            return Ok(response(&msg)?.clone());
        }
        unsupported(io, &msg)?;
    }
}
fn tool_details(tool: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(input) = tool.get("rawInput").filter(|v| !v.is_null()) {
        lines.push(serde_json::to_string_pretty(input).unwrap_or_default());
    }
    for location in tool["locations"].as_array().into_iter().flatten() {
        if let Some(path) = location["path"].as_str() {
            lines.push(path.to_owned())
        }
    }
    for entry in tool["content"].as_array().into_iter().flatten() {
        if entry["type"] == "diff" {
            lines.push(format!(
                "{}\n− {}\n+ {}",
                entry["path"].as_str().unwrap_or(""),
                entry["oldText"].as_str().unwrap_or(""),
                entry["newText"].as_str().unwrap_or("")
            ));
        } else if let Some(text) = entry.pointer("/content/text").and_then(Value::as_str) {
            lines.push(text.to_owned());
        }
    }
    lines.join("\n")
}
fn permission(
    io: &mut Pipe,
    msg: &Value,
    session: &str,
    ui: &Sender<Event>,
    log: &Sender<String>,
) -> Result<()> {
    let params = &msg["params"];
    let tool = &params["toolCall"];
    let options: Vec<(String, String)> = params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            Some((
                o["optionId"].as_str()?.to_owned(),
                o["name"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let title = tool["title"].as_str().unwrap_or("工具请求").to_owned();
    let mut outcome = json!({"outcome":"cancelled"});
    if params["sessionId"] == session && !options.is_empty() {
        let (decision, answer) = mpsc::channel();
        ui.send(Event::Permission(Permission {
            title: title.clone(),
            details: tool_details(tool),
            options: options.clone(),
            decision,
        }))
        .context("权限窗口已关闭")?;
        loop {
            if io.cancel.load(Ordering::Relaxed)
                || io.started.elapsed() >= Duration::from_secs(3600)
            {
                break;
            }
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(selected) => {
                    if let Some((id, name)) =
                        options.iter().find(|(id, _)| Some(id) == selected.as_ref())
                    {
                        outcome = json!({"outcome":"selected","optionId":id});
                        let _ = log.send(format!("权限 · {title} · {name}"));
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    ensure!(io.child.try_wait()?.is_none(), "等待权限时 ACP 进程已退出");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    io.send(json!({"jsonrpc":"2.0","id":msg["id"],"result":{"outcome":outcome}}))
}
fn session(
    cmd: Command,
    dir: &Path,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    log: &Sender<String>,
    ui: &Sender<Event>,
) -> Result<String> {
    let mut io = Pipe::open(cmd, dir, cancel.clone())?;
    request(
        &mut io,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"pinode","title":"PiNode","version":env!("CARGO_PKG_VERSION")}}),
    )?;
    let init = wait_response(&mut io, 1)?;
    ensure!(init["protocolVersion"] == 1, "执行器未协商 ACP v1");
    request(
        &mut io,
        2,
        "session/new",
        json!({"cwd":dir,"mcpServers":[]}),
    )?;
    let new = wait_response(&mut io, 2)?;
    let id = new["sessionId"].as_str().context("ACP 缺少会话 ID")?;
    let name = init
        .pointer("/agentInfo/name")
        .and_then(Value::as_str)
        .unwrap_or("ACP");
    let _ = log.send(format!("{name} · 会话 {id}"));
    request(
        &mut io,
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":prompt}]}),
    )?;
    let mut answer = String::new();
    loop {
        let msg = match io.next() {
            Ok(msg) => msg,
            Err(e) => {
                let _ = io.send(
                    json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
                );
                return Err(e);
            }
        };
        match msg["method"].as_str() {
            Some("session/request_permission") if msg.get("id").is_some() => {
                permission(&mut io, &msg, id, ui, log)?
            }
            Some("session/update") if msg["params"]["sessionId"] == id => {
                let u = &msg["params"]["update"];
                match u["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") => {
                        if let Some(text) = u.pointer("/content/text").and_then(Value::as_str) {
                            answer.push_str(text);
                            let _ = ui.send(Event::Text(text.to_owned()));
                        }
                    }
                    Some("tool_call" | "tool_call_update") => {
                        let title = u["title"]
                            .as_str()
                            .or(u["toolCallId"].as_str())
                            .unwrap_or("工具");
                        let state = u["status"].as_str().unwrap_or("");
                        let detail = tool_details(u);
                        let _ = log.send(format!(
                            "{title} {state}\n{}",
                            detail.chars().take(3000).collect::<String>()
                        ));
                    }
                    _ => {}
                }
            }
            None if msg["id"] == 3 => {
                let result = response(&msg)?;
                ensure!(
                    result["stopReason"] == "end_turn",
                    "ACP 结束状态 {}。{}",
                    result["stopReason"],
                    answer
                );
                ensure!(!cancel.load(Ordering::Relaxed), "用户已停止任务");
                return Ok(answer);
            }
            _ => unsupported(&mut io, &msg)?,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(mode: &str) -> Result<String> {
        let dir = tempfile::tempdir()?;
        let (log, _) = mpsc::channel();
        let (ui, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let choice = mode.to_owned();
        let handler = std::thread::spawn(move || {
            let mut text = String::new();
            let mut requests = 0;
            while let Ok(event) = events.recv_timeout(Duration::from_secs(5)) {
                match event {
                    Event::Text(s) => text.push_str(&s),
                    Event::Permission(p) => {
                        assert_eq!(p.options.len(), 2);
                        assert!(p.details.contains("combat.txt") && p.details.contains("7"));
                        requests += 1;
                        if choice == "stop" {
                            flag.store(true, Ordering::Relaxed)
                        } else {
                            p.decision.send(Some(choice.clone())).unwrap();
                        }
                    }
                }
            }
            (requests, text)
        });
        let mut cmd = command("node");
        cmd.arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/acp.cjs"
        ))
        .arg(mode);
        let reply = session(cmd, dir.path(), "test", stop, &log, &ui);
        drop(ui);
        let (requests, text) = handler.join().unwrap();
        if mode != "auth" {
            assert_eq!(requests, 1)
        }
        if let Ok(s) = &reply {
            assert_eq!(&text, s)
        }
        reply
    }
    #[test]
    fn permissions_and_streaming() -> Result<()> {
        assert_eq!(fixture("yes")?, "start yes");
        assert_eq!(fixture("no")?, "start no");
        Ok(())
    }
    #[test]
    fn cancel_while_permission_open() {
        assert!(fixture("stop").unwrap_err().to_string().contains("停止"));
    }
    #[test]
    fn missing_login() {
        assert!(fixture("auth").unwrap_err().to_string().contains("登录"));
    }
    #[test]
    #[ignore = "requires the installed Google CLI; sends no model prompt"]
    fn official_google_handshake() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut io = Pipe::open(
            google_command()?,
            dir.path(),
            Arc::new(AtomicBool::new(false)),
        )?;
        request(
            &mut io,
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"pinode","version":"0.1.0"}}),
        )?;
        let result = wait_response(&mut io, 1)?;
        assert_eq!(result["protocolVersion"], 1);
        assert!(
            result["authMethods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == "oauth-personal")
        );
        Ok(())
    }
}
