use crate::project::{command, data_dir};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
pub mod acp;
pub mod external;
mod pi_tool;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

pub const GPT_MODEL: &str = "openai/gpt-6.2-sol";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    PiChatGpt,
    Codex,
    CodexAcp,
    Antigravity,
    Pi,
    Claude,
    Gemini,
    WebRead,
    Mcp,
    Blender,
    RustTests,
    Manual,
}
impl Route {
    const ALL: [Self; 12] = [
        Self::PiChatGpt,
        Self::Codex,
        Self::CodexAcp,
        Self::Antigravity,
        Self::Pi,
        Self::Claude,
        Self::Gemini,
        Self::WebRead,
        Self::Mcp,
        Self::Blender,
        Self::RustTests,
        Self::Manual,
    ];
    pub fn selectable() -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(|r| !matches!(r, Self::Codex | Self::CodexAcp))
    }
    pub fn is_external(self) -> bool {
        matches!(self, Self::WebRead | Self::Mcp | Self::Blender)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::PiChatGpt => "Pi · GPT 订阅（本地会话）",
            Self::Codex => "Codex · ChatGPT 订阅",
            Self::CodexAcp => "GPT · Codex ACP",
            Self::Antigravity => "Antigravity · Google 账号",
            Self::Pi => "Pi · 自选模型",
            Self::Claude => "Claude Code · Claude 订阅",
            Self::Gemini => "Gemini CLI · API key",
            Self::WebRead => "网页读取 · HTTP",
            Self::Mcp => "MCP 工具 · 本地 stdio",
            Self::Blender => "Blender · 导出 GLB",
            Self::RustTests => "运行 Rust 测试 · 本地",
            Self::Manual => "手动修改 · 本地",
        }
    }
}
fn pi_profile() -> Result<PathBuf> {
    let dirs = directories::BaseDirs::new().context("找不到 Pi 的用户目录")?;
    let Some(value) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) else {
        return Ok(dirs.home_dir().join(".pi/agent"));
    };
    let path = PathBuf::from(value);
    if let Ok(suffix) = path.strip_prefix("~") {
        return Ok(dirs.home_dir().join(suffix));
    }
    Ok(std::path::absolute(path)?)
}
fn check_chatgpt_login(profile: &Path) -> Result<()> {
    let hint = "请先点击「在 Pi 中登录 ChatGPT」，完成订阅授权后再执行。";
    let bytes = match fs::read(profile.join("auth.json")) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => bail!("{hint}"),
        Err(err) => return Err(err).context("无法读取 Pi 登录状态"),
    };
    let auth: Value = serde_json::from_slice(&bytes).context("无法解析 Pi 登录状态")?;
    let credential = &auth["openai"];
    ensure!(
        credential["type"] == "oauth"
            && ["access", "refresh"]
                .iter()
                .all(|key| credential[key].as_str().is_some_and(|v| !v.is_empty()))
            && credential["expires"].is_number(),
        "{hint}"
    );
    Ok(())
}
pub fn require_pi_chatgpt() -> Result<()> {
    check_chatgpt_login(&pi_profile()?)
}
#[cfg(test)]
mod subscription_tests {
    use super::*;

    #[test]
    fn gpt_defaults_to_pi_and_new_turns_cannot_select_a_codex_thread() {
        assert!(Route::default() == Route::PiChatGpt);
        assert!(Route::selectable().next() == Some(Route::PiChatGpt));
        assert!(!Route::selectable().any(|r| matches!(r, Route::Codex | Route::CodexAcp)));
    }

    #[test]
    fn subscription_requires_pis_own_openai_oauth_login() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let auth = dir.path().join("auth.json");
        assert!(check_chatgpt_login(dir.path()).is_err());
        for invalid in [
            json!({}),
            json!({"openai":{"type":"api_key","key":"test"}}),
            json!({"openai":{"type":"oauth"}}),
        ] {
            fs::write(&auth, invalid.to_string())?;
            assert!(check_chatgpt_login(dir.path()).is_err());
        }
        fs::write(
            &auth,
            json!({"openai":{"type":"oauth","access":"test","refresh":"test","expires":1}})
                .to_string(),
        )?;
        check_chatgpt_login(dir.path())
    }
}
pub fn packaged(name: &str) -> Result<Command> {
    let rel = match name {
        "pi" => "@earendil-works/pi-coding-agent/dist/bundle/cli.js",
        "gemini" => "@google/gemini-cli/bundle/gemini.js",
        _ => bail!("未知运行时"),
    };
    let js = data_dir()?.join("runtime/node_modules").join(rel);
    if js.is_file() {
        let mut c = command("node");
        c.arg(js);
        Ok(c)
    } else {
        Ok(command(name))
    }
}
fn codex_command() -> Command {
    // Desktop-launched processes may not inherit the Codex app's private PATH.
    let configured = data_dir()
        .ok()
        .and_then(|d| fs::read_to_string(d.join("codex-path.txt")).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_file());
    command(configured.unwrap_or_else(|| PathBuf::from("codex")))
}
fn claude_command() -> Command {
    let exe = data_dir()
        .ok()
        .map(|d| d.join("runtime/node_modules/@anthropic-ai/claude-code-win32-x64/claude.exe"))
        .filter(|p| p.is_file());
    command(exe.unwrap_or_else(|| PathBuf::from("claude")))
}
fn login_command(route: Route) -> Result<Command> {
    let cmd = match route {
        Route::PiChatGpt => {
            let mut c = packaged("pi")?;
            c.env("PI_CODING_AGENT_DIR", pi_profile()?)
                .args(["auth", "login", "openai"]);
            c
        }
        Route::Claude => {
            let mut c = claude_command();
            c.args(["auth", "login"]);
            c
        }
        Route::Antigravity => {
            let mut c = acp::google_command()?;
            c.arg("--login");
            c
        }
        Route::Codex | Route::CodexAcp => {
            let mut c = codex_command();
            c.arg("login");
            c
        }
        _ => bail!("此执行器无需浏览器登录"),
    };
    Ok(cmd)
}
pub fn login(route: Route) -> Result<()> {
    let mut cmd = login_command(route)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000010);
    }
    cmd.spawn()?;
    Ok(())
}
pub fn login_console(route: Route, json: bool) -> Result<()> {
    let mut cmd = login_command(route)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0);
    }
    if json {
        cmd.stdout(Stdio::from(std::io::stderr()));
    }
    let status = cmd
        .status()
        .with_context(|| format!("启动 {} 登录失败", route.name()))?;
    ensure!(status.success(), "{} 登录退出状态：{status}", route.name());
    Ok(())
}
struct Pipe {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    diagnostic: Arc<std::sync::Mutex<String>>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.input.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            {
                let _ = command("taskkill")
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .output();
            }
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
impl Pipe {
    fn open(mut cmd: Command, dir: &Path, cancel: Arc<AtomicBool>) -> Result<Self> {
        let mut child = cmd
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("无法启动执行器，请检查它的安装位置")?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::sync_channel(256);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let diagnostic = Arc::new(std::sync::Mutex::new(String::new()));
        let shared = diagnostic.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr)
                .lines()
                .map_while(std::result::Result::ok)
            {
                let mut s = shared.lock().unwrap();
                if s.len() > 4000 {
                    s.clear()
                }
                s.push_str(&line);
                s.push('\n');
            }
        });
        Ok(Self {
            input: child.stdin.take(),
            child,
            lines,
            diagnostic,
            cancel,
            started: Instant::now(),
        })
    }
    fn send(&mut self, v: Value) -> Result<()> {
        let input = self.input.as_mut().context("执行器输入已关闭")?;
        writeln!(input, "{v}")?;
        input.flush()?;
        Ok(())
    }
    fn next(&self) -> Result<Value> {
        loop {
            ensure!(!self.cancel.load(Ordering::Relaxed), "用户已停止任务");
            ensure!(
                self.started.elapsed() < Duration::from_secs(3600),
                "执行超过一小时，已停止"
            );
            match self.lines.recv_timeout(Duration::from_millis(120)) {
                Ok(v) => {
                    let line = v?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    return serde_json::from_str(&line).context("执行器返回无效的 JSON 事件");
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => bail!("执行器提前退出。{}", self.diagnostic.lock().unwrap().trim()),
            }
        }
    }
    fn request(&mut self, id: i64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        loop {
            let v = self.next()?;
            if v["id"] == id && v.get("method").is_none() {
                if let Some(e) = v.get("error") {
                    bail!("{method}: {e}")
                }
                return Ok(v["result"].clone());
            }
            self.decline(&v)?;
        }
    }
    fn decline(&mut self, v: &Value) -> Result<()> {
        if v.get("id").is_some() && v.get("method").is_some() {
            self.send(json!({"id":v["id"],"error":{"code":-32601,"message":"PiNode does not handle this interactive request"}}))?;
        }
        Ok(())
    }
}
fn codex(
    dir: &Path,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
) -> Result<String> {
    let mut cmd = codex_command();
    cmd.args(["app-server", "-c", "model_provider=\"openai\""]);
    let mut io = Pipe::open(cmd, dir, cancel)?;
    io.request(1,"initialize",json!({"clientInfo":{"name":"pinode","title":"PiNode","version":"0.1.0"},"capabilities":{"experimentalApi":true}}))?;
    io.send(json!({"method":"initialized"}))?;
    let account = io.request(2, "account/read", json!({}))?;
    ensure!(
        account["account"]["type"] == "chatgpt",
        "请先在官方 Codex 中用 ChatGPT 登录"
    );
    let t=io.request(3,"thread/start",json!({"cwd":dir,"sandbox":"workspace-write","approvalPolicy":"never","modelProvider":"openai","dynamicTools":[crate::files::spec()],"developerInstructions":"Use pinode_files for all ordinary project file access. If a shell is unavailable, keep using pinode_files for file operations."}))?;
    let tid = t["thread"]["id"].as_str().context("缺少 Codex thread ID")?;
    let _ = live.send(format!("Codex thread · {tid}"));
    // Notifications may precede the turn/start acknowledgement; consume both in the same loop.
    io.send(json!({"id":4,"method":"turn/start","params":{"threadId":tid,"input":[{"type":"text","text":prompt,"text_elements":[]}]}}))?;
    let mut reply = String::new();
    loop {
        let v = io.next()?;
        if v["id"] == 4 && v.get("error").is_some() {
            bail!("Codex: {}", v["error"])
        }
        match v["method"].as_str() {
            Some("item/tool/call") if v["params"]["tool"] == "pinode_files" => {
                let args = &v["params"]["arguments"];
                let result = crate::files::run(dir, args);
                let ok = result.is_ok();
                let body = result.unwrap_or_else(|e| format!("{e:#}"));
                let _ = live.send(format!(
                    "文件 · {} {} · {}",
                    args["action"],
                    args["path"],
                    if ok { "完成" } else { "失败" }
                ));
                io.send(json!({"id":v["id"],"result":{"success":ok,"contentItems":[{"type":"inputText","text":body}]}}))?;
            }
            Some("item/completed") => {
                let item = &v["params"]["item"];
                if item["type"] == "agentMessage" {
                    if let Some(s) = item["text"].as_str() {
                        reply = s.to_owned();
                    }
                } else if let Some(t) = item["type"].as_str() {
                    let detail = item["aggregatedOutput"]
                        .as_str()
                        .or_else(|| item["command"].as_str())
                        .unwrap_or("");
                    let _ = live.send(format!(
                        "Codex · {t} {}",
                        detail.chars().take(2000).collect::<String>()
                    ));
                }
            }
            Some("turn/completed") => {
                let t = &v["params"]["turn"];
                ensure!(
                    t["status"] == "completed",
                    "Codex {}: {}",
                    t["status"],
                    t["error"]
                );
                return Ok(reply);
            }
            _ => io.decline(&v)?,
        }
    }
}
fn pi(
    dir: &Path,
    prompt: &str,
    model: &str,
    subscription: bool,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
    tool: Option<external::Invocation>,
) -> Result<String> {
    ensure!(
        model.contains('/'),
        "Pi 需要 provider/model，例如 openai/gpt-6.2-sol"
    );
    let mut cmd = packaged("pi")?;
    if subscription {
        let profile = pi_profile()?;
        check_chatgpt_login(&profile)?;
        cmd.env("PI_CODING_AGENT_DIR", profile)
            .env_remove("OPENAI_API_KEY");
    }
    cmd.args(["--mode", "rpc", "--no-session", "--model", model]);
    let mut configured_tool = tool
        .map(|invocation| pi_tool::ConfiguredTool::attach(&mut cmd, invocation))
        .transpose()?;
    let mut io = Pipe::open(cmd, dir, cancel.clone())?;
    if let Some(tool) = &configured_tool {
        tool.confirm_loaded(&mut io)?;
    }
    io.send(json!({"type":"prompt","message":prompt,"id":"turn"}))?;
    let mut answer = String::new();
    let mut failure = None;
    loop {
        let v = io.next()?;
        match v["type"].as_str() {
            Some("response") if v["success"] == false => bail!("Pi: {}", v["error"]),
            Some("tool_execution_start") => {
                let _ = live.send(format!("Pi · {}", v["toolName"]));
            }
            Some("extension_ui_request") => {
                let response = match &mut configured_tool {
                    Some(tool) => tool.response(&v, dir, cancel.clone(), live),
                    None => pi_tool::cancelled_dialog(&v),
                };
                io.send(response)?;
            }
            Some("message_end") if v["message"]["role"] == "assistant" => {
                let m = &v["message"];
                failure = match m["stopReason"].as_str() {
                    Some("error" | "aborted") => {
                        Some(m["errorMessage"].as_str().unwrap_or("Pi 中止").to_owned())
                    }
                    _ => None,
                };
                answer = m["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            Some("agent_settled") => {
                if let Some(e) = failure {
                    bail!("{e}")
                }
                ensure!(
                    v["aborted"] != true && !answer.is_empty(),
                    "Pi 未返回完成结果"
                );
                return Ok(answer);
            }
            _ => {}
        }
    }
}
fn gemini(
    dir: &Path,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
) -> Result<String> {
    ensure!(
        std::env::var("GEMINI_API_KEY").is_ok_and(|v| !v.trim().is_empty()),
        "Gemini API key 未配置。请设置 GEMINI_API_KEY 后重新启动 PiNode。"
    );
    let mut cmd = packaged("gemini")?;
    let home = data_dir()?.join("gemini-api");
    let config = home.join(".gemini");
    fs::create_dir_all(&config)?;
    let settings = config.join("settings.json");
    fs::write(
        &settings,
        r#"{"security":{"auth":{"selectedType":"gemini-api-key","enforcedType":"gemini-api-key"}}}"#,
    )?;
    cmd.env("GEMINI_CLI_HOME", &home)
        .env("GEMINI_DEFAULT_AUTH_TYPE", "gemini-api-key")
        .args([
            "-p",
            "请执行标准输入中的任务。",
            "--output-format",
            "stream-json",
            "--skip-trust",
            "--approval-mode",
            "auto_edit",
        ]);
    let mut io = Pipe::open(cmd, dir, cancel)?;
    let mut stdin = io.input.take().context("无法发送输入")?;
    stdin.write_all(prompt.as_bytes())?;
    drop(stdin);
    let mut reply = String::new();
    loop {
        let v = io.next()?;
        match v["type"].as_str() {
            Some("message") if v["role"] == "assistant" => {
                reply.push_str(v["content"].as_str().unwrap_or(""))
            }
            Some("tool_use") => {
                let _ = live.send(format!("Gemini · {}", v["tool_name"]));
            }
            Some("error") if v["severity"] == "error" => bail!("Gemini: {}", v["message"]),
            Some("result") => {
                ensure!(v["status"] == "success", "Gemini: {}", v["error"]);
                return Ok(reply);
            }
            _ => {}
        }
    }
}
pub fn execute(
    route: Route,
    dir: &Path,
    prompt: &str,
    model: &str,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
    ui: &Sender<acp::Event>,
) -> Result<String> {
    match route {
        Route::Codex => codex(dir, prompt, cancel, live),
        Route::Antigravity | Route::CodexAcp => acp::run(route, dir, prompt, cancel, live, ui),
        Route::PiChatGpt => pi(dir, prompt, GPT_MODEL, true, cancel, live, None),
        Route::Pi => pi(dir, prompt, model, false, cancel, live, None),
        Route::Claude => claude(dir, prompt, cancel, live),
        Route::Gemini => gemini(dir, prompt, cancel, live),
        Route::RustTests => rust_tests(dir, cancel),
        Route::Manual => Err(anyhow!("手动编辑须从工作副本保存")),
        Route::WebRead | Route::Mcp | Route::Blender => Err(anyhow!("请先填写外部工具参数")),
    }
}

pub fn validate_pi_tool(invocation: &external::Invocation) -> Result<()> {
    match invocation {
        external::Invocation::Mcp { name, .. } => ensure!(
            name.as_ref().is_some_and(|name| !name.trim().is_empty()),
            "请填写允许 Pi 调用的 MCP 工具名"
        ),
        external::Invocation::Blender { program, .. } => ensure!(
            program
                .as_ref()
                .is_some_and(|program| program.is_absolute() && program.is_file()),
            "请为 Pi 工具指定 Blender 可执行文件的完整路径"
        ),
        external::Invocation::WebRead { .. } => {}
    }
    Ok(())
}

pub fn execute_pi_with_tool(
    route: Route,
    dir: &Path,
    prompt: &str,
    model: &str,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
    invocation: external::Invocation,
) -> Result<String> {
    validate_pi_tool(&invocation)?;
    match route {
        Route::PiChatGpt => pi(dir, prompt, GPT_MODEL, true, cancel, live, Some(invocation)),
        Route::Pi => pi(dir, prompt, model, false, cancel, live, Some(invocation)),
        _ => bail!("此执行方式不支持绑定 Pi 工具"),
    }
}

pub fn require_claude() -> Result<()> {
    let status = claude_command()
        .args(["auth", "status", "--json"])
        .output()?;
    let auth: Value =
        serde_json::from_slice(&status.stdout).context("无法确认 Claude Code 的登录方式")?;
    ensure!(
        auth["loggedIn"] == true && auth["authMethod"] == "claude.ai",
        "请使用 Claude Code 登录 Claude 订阅账号"
    );
    Ok(())
}

fn claude(
    dir: &Path,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
) -> Result<String> {
    require_claude()?;
    let mut cmd = claude_command();
    cmd.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "acceptEdits",
    ]);
    let mut io = Pipe::open(cmd, dir, cancel)?;
    let mut input = io.input.take().context("无法发送输入")?;
    input.write_all(prompt.as_bytes())?;
    drop(input);
    loop {
        let v = io.next()?;
        match v["type"].as_str() {
            Some("assistant") => {
                for part in v["message"]["content"].as_array().into_iter().flatten() {
                    if part["type"] == "tool_use" {
                        let _ = live.send(format!("Claude Code · {}", part["name"]));
                    }
                }
            }
            Some("result") => {
                ensure!(
                    v["is_error"] != true && v["subtype"] == "success",
                    "Claude Code: {}",
                    v["result"]
                );
                return Ok(v["result"].as_str().unwrap_or_default().to_owned());
            }
            _ => {}
        }
    }
}

fn rust_tests(dir: &Path, cancel: Arc<AtomicBool>) -> Result<String> {
    let (ok, log) = cargo_tests(dir, &[], cancel)?;
    ensure!(ok, "cargo test 失败\n{log}");
    Ok(format!("cargo test 通过\n{log}"))
}

pub(crate) fn cargo_tests(
    dir: &Path,
    args: &[&str],
    cancel: Arc<AtomicBool>,
) -> Result<(bool, String)> {
    ensure!(
        dir.join("Cargo.toml").is_file(),
        "此工作副本根目录缺少 Cargo.toml"
    );
    let compiler = data_dir()?.join("gcc/mingw64/bin");
    let cargo_home = directories::BaseDirs::new()
        .context("用户目录不可用")?
        .home_dir()
        .join(".cargo/bin");
    let mut cmd = if cfg!(windows)
        && compiler.join("gcc.exe").is_file()
        && cargo_home.join("cargo.exe").is_file()
    {
        let mut cmd = command(cargo_home.join("cargo.exe"));
        let mut paths = vec![compiler, cargo_home];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        cmd.env("PATH", std::env::join_paths(paths)?)
            .arg("+stable-x86_64-pc-windows-gnu");
        cmd
    } else {
        command("cargo")
    };
    cmd.arg("test").args(args).env("CARGO_TERM_COLOR", "never");
    let mut io = Pipe::open(cmd, dir, cancel)?;
    io.input.take();
    let mut log = String::new();
    loop {
        ensure!(!io.cancel.load(Ordering::Relaxed), "测试已取消");
        ensure!(io.started.elapsed() < Duration::from_secs(3600), "测试超时");
        match io.lines.recv_timeout(Duration::from_millis(120)) {
            Ok(line) => {
                let line = line?;
                if log.len() > 64000 {
                    log.clear();
                    log.push_str("（保留最近的测试输出）\n");
                }
                log.push_str(&line);
                log.push('\n');
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = io.child.wait()?;
    log.push_str(&io.diagnostic.lock().unwrap());
    Ok((status.success(), log))
}
