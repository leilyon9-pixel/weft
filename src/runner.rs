use crate::project::{command, data_dir};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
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
    Pi,
    RustTests,
    Manual,
}
impl Route {
    const ALL: [Self; 4] = [Self::PiChatGpt, Self::Pi, Self::RustTests, Self::Manual];
    pub fn selectable() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter()
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::PiChatGpt => "Pi · GPT 订阅（本地会话）",
            Self::Pi => "Pi · 自选模型",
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
    fn gpt_defaults_to_pi() {
        assert!(Route::default() == Route::PiChatGpt);
        assert!(Route::selectable().next() == Some(Route::PiChatGpt));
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
fn login_command(route: Route) -> Result<Command> {
    let cmd = match route {
        Route::PiChatGpt => {
            let mut c = packaged("pi")?;
            c.env("PI_CODING_AGENT_DIR", pi_profile()?)
                .args(["auth", "login", "openai"]);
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
/// Ends the whole process tree when dropped before the child has exited.
struct Tree(Child);
impl Drop for Tree {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            {
                let _ = command("taskkill")
                    .args(["/PID", &self.0.id().to_string(), "/T", "/F"])
                    .output();
            }
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Makes everything this process starts end with it, however it ends, so a
/// killed run leaves no agent or build changing files behind its back.
pub(crate) fn bind_children() -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::GetCurrentProcess,
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` outlives the call that reads it and its size is
        // given. The job handle is kept open on purpose: Windows closes it
        // when this process ends, which ends the rest of the job.
        let bound = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            !job.is_null()
                && SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                ) != 0
                && AssignProcessToJobObject(job, GetCurrentProcess()) != 0
        };
        ensure!(bound, "无法约束子进程：{}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// When a run may no longer continue: the user stopped it or time ran out.
#[derive(Clone)]
pub(crate) struct Limit {
    pub cancel: Arc<AtomicBool>,
    pub timeout: Duration,
}
impl Limit {
    fn hour(cancel: Arc<AtomicBool>) -> Self {
        Self {
            cancel,
            timeout: Duration::from_secs(3600),
        }
    }
    fn check(&self, started: Instant) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), "用户已停止任务");
        ensure!(
            started.elapsed() < self.timeout,
            "执行超过 {} 分钟，已停止",
            self.timeout.as_secs() / 60
        );
        Ok(())
    }
}

/// Runs a command to the end with both output streams written to `log`.
pub(crate) fn run_logged(
    mut cmd: Command,
    dir: &Path,
    log: &fs::File,
    limit: &Limit,
) -> Result<ExitStatus> {
    let mut tree = Tree(
        cmd.current_dir(dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
            .with_context(|| format!("无法启动 {}", cmd.get_program().display()))?,
    );
    let started = Instant::now();
    loop {
        if let Some(status) = tree.0.try_wait()? {
            return Ok(status);
        }
        limit.check(started)?;
        thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) struct Pipe {
    input: Option<ChildStdin>,
    child: Tree,
    lines: Receiver<std::io::Result<String>>,
    diagnostic: Arc<std::sync::Mutex<String>>,
    limit: Limit,
    started: Instant,
}
impl Pipe {
    pub(crate) fn open(mut cmd: Command, dir: &Path, limit: Limit) -> Result<Self> {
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
            child: Tree(child),
            lines,
            diagnostic,
            limit,
            started: Instant::now(),
        })
    }
    pub(crate) fn send(&mut self, v: Value) -> Result<()> {
        let input = self.input.as_mut().context("执行器输入已关闭")?;
        writeln!(input, "{v}")?;
        input.flush()?;
        Ok(())
    }
    pub(crate) fn next(&self) -> Result<Value> {
        loop {
            self.limit.check(self.started)?;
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
}
fn pi(
    dir: &Path,
    prompt: &str,
    model: &str,
    subscription: bool,
    cancel: Arc<AtomicBool>,
    live: &Sender<String>,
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
    let mut io = Pipe::open(cmd, dir, Limit::hour(cancel))?;
    let answer = pi_turn(&mut io, prompt, |v| {
        if v["type"] == "tool_execution_start" {
            let _ = live.send(format!("Pi · {}", v["toolName"]));
        }
        Ok(None)
    })?;
    ensure!(!answer.is_empty(), "Pi 未返回完成结果");
    Ok(answer)
}

/// Sends one prompt over Pi's rpc protocol and returns the final reply once Pi
/// has settled. Model errors only appear in the event stream, so they are
/// turned into an error here. `observe` sees every event and can end the turn.
/// When the event is a dialog request from an extension, the text it returns is
/// the answer; without one the dialog is cancelled.
pub(crate) fn pi_turn(
    io: &mut Pipe,
    prompt: &str,
    mut observe: impl FnMut(&Value) -> Result<Option<String>>,
) -> Result<String> {
    io.send(json!({"type":"prompt","message":prompt,"id":"turn"}))?;
    let mut answer = String::new();
    let mut failure = None;
    loop {
        let v = io.next()?;
        let answer_to_dialog = observe(&v)?;
        match v["type"].as_str() {
            Some("response") if v["success"] == false => bail!("Pi: {}", v["error"]),
            Some("extension_ui_request") => io.send(match answer_to_dialog {
                Some(value) => json!({"type":"extension_ui_response","id":v["id"],"value":value}),
                None => json!({"type":"extension_ui_response","id":v["id"],"cancelled":true}),
            })?,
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
                ensure!(v["aborted"] != true, "Pi 已中止");
                return Ok(answer);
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
) -> Result<String> {
    match route {
        Route::PiChatGpt => pi(dir, prompt, GPT_MODEL, true, cancel, live),
        Route::Pi => pi(dir, prompt, model, false, cancel, live),
        Route::RustTests => rust_tests(dir, cancel),
        Route::Manual => Err(anyhow!("手动编辑须从工作副本保存")),
    }
}

fn rust_tests(dir: &Path, cancel: Arc<AtomicBool>) -> Result<String> {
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
    cmd.arg("test").env("CARGO_TERM_COLOR", "never");
    let mut io = Pipe::open(cmd, dir, Limit::hour(cancel))?;
    io.input.take();
    let mut log = String::new();
    loop {
        io.limit.check(io.started)?;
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
    let status = io.child.0.wait()?;
    log.push_str(&io.diagnostic.lock().unwrap());
    ensure!(status.success(), "cargo test 失败\n{log}");
    Ok(format!("cargo test 通过\n{log}"))
}
