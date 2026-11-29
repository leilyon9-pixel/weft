use super::{
    Record,
    process::{self, ChildGuard},
    save_json, short,
};
use crate::project::command;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    thread,
    time::{Duration, Instant},
};

const VERSION: &str = "2025-11-25";
const VERSIONS: &[&str] = &[VERSION, "2025-06-18", "2025-03-26", "2024-11-05"];
const MESSAGE_LIMIT: usize = 2 * 1024 * 1024;

pub(super) struct Request {
    pub program: String,
    pub args: Vec<String>,
    pub name: Option<String>,
    pub arguments: Value,
}

impl Request {
    pub fn run(
        self,
        worktree: &Path,
        results: &Path,
        cancel: Arc<AtomicBool>,
        record: &mut Record,
    ) -> Result<String> {
        ensure!(!self.program.trim().is_empty(), "请填写 MCP 服务程序");
        ensure!(self.arguments.is_object(), "MCP 工具参数需为 JSON 对象");
        ensure!(
            self.args.len() <= 128 && self.args.iter().map(String::len).sum::<usize>() <= 24000,
            "MCP 启动参数过长"
        );
        ensure!(
            self.name
                .as_ref()
                .is_none_or(|name| !name.trim().is_empty() && name.len() <= 256),
            "MCP 工具名称无效"
        );
        record.source("服务启动程序", &self.program);
        if let Some(name) = &self.name {
            record.source("工具名称", name);
        }
        let mut cmd = command(&self.program);
        cmd.args(self.args);
        let mut connection = Connection::open(cmd, worktree, cancel)?;
        let init = connection.request(
            "initialize",
            json!({
                "protocolVersion": VERSION,
                "capabilities": {},
                "clientInfo": {"name":"PiNode","version":env!("CARGO_PKG_VERSION")}
            }),
        )?;
        let version = init["protocolVersion"]
            .as_str()
            .context("缺少 MCP 协议版本")?;
        record.source("MCP 协议版本", short(version, 40));
        ensure!(
            VERSIONS.contains(&version),
            "服务提供了不受支持的 MCP 协议版本 {version}"
        );
        if let Some(server) = init["serverInfo"]["name"].as_str() {
            let release = init["serverInfo"]["version"].as_str().unwrap_or("");
            record.source("MCP 服务", short(&format!("{server} {release}"), 250));
        }
        connection.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?;
        ensure!(
            init["capabilities"]["tools"].is_object(),
            "MCP 服务未声明工具能力"
        );
        if let Some(name) = self.name {
            let result = connection.request(
                "tools/call",
                json!({"name": name, "arguments": self.arguments}),
            )?;
            save_json(results, "mcp-result.json", &result)?;
            record.add_file("MCP 返回值", "mcp-result.json", false);
            let preview = result["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .take(24)
                .collect::<Vec<_>>()
                .join("\n");
            ensure!(
                result["isError"] != true,
                "MCP 工具返回错误\n{}",
                short(&preview, 1200)
            );
            ensure!(
                result["content"].is_array() || result.get("structuredContent").is_some(),
                "MCP 工具返回值缺少内容"
            );
            if preview.is_empty() {
                Ok(format!("MCP 工具 {name} 已完成，可查看返回值。"))
            } else {
                Ok(format!(
                    "MCP 工具 {name}\n\n返回摘录\n{}",
                    short(&preview, 1200)
                ))
            }
        } else {
            let tools = connection.list()?;
            let count = tools.len();
            let names = tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .take(20)
                .collect::<Vec<_>>()
                .join("、");
            save_json(results, "mcp-tools.json", &json!({"tools":tools}))?;
            record.add_file("MCP 工具与参数说明", "mcp-tools.json", false);
            Ok(format!("发现 {count} 个 MCP 工具\n{}", short(&names, 1200)))
        }
    }
}

struct Connection {
    input: Option<mpsc::SyncSender<Vec<u8>>>,
    messages: mpsc::Receiver<Result<Value>>,
    diagnostic: Arc<Mutex<Vec<u8>>>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    next_id: u64,
    child: ChildGuard,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_millis(150);
        while matches!(self.child.0.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Connection {
    fn open(mut cmd: Command, dir: &Path, cancel: Arc<AtomicBool>) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(60);
        process::check(&cancel, deadline)?;
        let mut child = ChildGuard(
            cmd.current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("无法启动 MCP 服务")?,
        );
        let mut stdin = child.0.stdin.take().context("缺少 MCP 标准输入")?;
        let stdout = child.0.stdout.take().context("缺少 MCP 标准输出")?;
        let mut stderr = child.0.stderr.take().context("缺少 MCP 错误输出")?;
        let diagnostic = Arc::new(Mutex::new(Vec::new()));
        let diagnostic_writer = diagnostic.clone();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut buffer) {
                let mut output = diagnostic_writer.lock().unwrap();
                let count = count.min(4096 - output.len());
                output.extend_from_slice(&buffer[..count]);
            }
        });
        let (send, messages) = mpsc::sync_channel(4);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                let count = match (&mut reader)
                    .take(MESSAGE_LIMIT as u64 + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(count @ 1..) => count,
                    Ok(_) => break,
                    Err(error) => {
                        let _ = send.send(Err(error.into()));
                        break;
                    }
                };
                if count > MESSAGE_LIMIT {
                    let _ = send.send(Err(anyhow::anyhow!("MCP 单条消息超过 2 MiB")));
                    break;
                }
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let message = serde_json::from_slice(&line).context("MCP 标准输出包含无效 JSON");
                if send.send(message).is_err() {
                    break;
                }
            }
        });
        let (input, requests) = mpsc::sync_channel::<Vec<u8>>(8);
        thread::spawn(move || {
            for request in requests {
                if stdin
                    .write_all(&request)
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            input: Some(input),
            messages,
            diagnostic,
            cancel,
            deadline,
            next_id: 1,
            child,
        })
    }

    fn send(&self, message: Value) -> Result<()> {
        process::check(&self.cancel, self.deadline)?;
        let mut bytes = serde_json::to_vec(&message)?;
        ensure!(bytes.len() < MESSAGE_LIMIT, "MCP 请求超过 2 MiB");
        bytes.push(b'\n');
        self.input
            .as_ref()
            .context("MCP 服务输入已关闭")?
            .try_send(bytes)
            .context("MCP 服务无法接收输入")
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        loop {
            process::check(&self.cancel, self.deadline)?;
            let message = match self.messages.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => message?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let diagnostic = self.diagnostic.lock().unwrap();
                    bail!(
                        "MCP 服务提前退出\n{}",
                        short(&String::from_utf8_lossy(&diagnostic), 1400)
                    );
                }
            };
            ensure!(
                message["jsonrpc"] == "2.0",
                "MCP 服务返回了无效的 JSON-RPC 版本"
            );
            if let Some(server_method) = message["method"].as_str() {
                if let Some(server_id) = message.get("id") {
                    let response = if server_method == "ping" {
                        json!({"jsonrpc":"2.0","id":server_id,"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":server_id,"error":{"code":-32601,"message":"Client capability unavailable"}})
                    };
                    self.send(response)?;
                }
            } else if message["id"] == id {
                if let Some(error) = message.get("error") {
                    bail!("MCP {method}: {}", short(&error.to_string(), 1200));
                }
                return message
                    .get("result")
                    .cloned()
                    .context("MCP 返回缺少 result");
            }
        }
    }

    fn list(&mut self) -> Result<Vec<Value>> {
        let mut cursor = None;
        let mut tools = Vec::new();
        let mut size = 0;
        for _ in 0..24 {
            let result = self.request(
                "tools/list",
                cursor
                    .take()
                    .map_or_else(|| json!({}), |cursor: String| json!({"cursor":cursor})),
            )?;
            let page = result["tools"].as_array().context("缺少 MCP 工具列表")?;
            size += serde_json::to_vec(page)?.len();
            ensure!(size <= MESSAGE_LIMIT, "MCP 工具列表超过 2 MiB");
            tools.extend(page.iter().cloned());
            cursor = result["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        }
        bail!("MCP 工具列表超过 24 页")
    }
}
