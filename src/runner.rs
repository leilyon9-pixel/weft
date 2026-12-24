use crate::sys::{command, runtime_dir};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) fn pi_profile() -> Result<PathBuf> {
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

pub fn packaged(name: &str) -> Result<Command> {
    packaged_with_env(name, &Default::default())
}

pub(crate) fn packaged_with_env(
    name: &str,
    env: &BTreeMap<String, String>,
) -> Result<Command> {
    let rel = match name {
        "pi" => "@earendil-works/pi-coding-agent/dist/bundle/cli.js",
        _ => bail!("未知运行时"),
    };
    let js = runtime_dir()?.join("node_modules").join(rel);
    let mut cmd = if js.is_file() {
        let mut c = command("node");
        c.arg(js);
        c
    } else {
        command(name)
    };
    // Apply workflow overrides first so they cannot restore a removed variable.
    cmd.envs(env).env("PI_CODING_AGENT_DIR", pi_profile()?);
    subscription_env(&mut cmd);
    Ok(cmd)
}

/// Variables that would move an official CLI off its saved subscription login:
/// another credential or token, another provider, another endpoint or extra
/// request content. Proxy, certificate and login-directory variables stay.
pub(crate) const BYPASS_KEYS: &[&str] = &[
    // Claude Code: cloud providers and their authentication.
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
    // Claude Code: keys and tokens.
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_OAUTH_TOKEN",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
    "CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR",
    "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
    // Claude Code: profiles and workload identity.
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_CONFIG_DIR",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "ANTHROPIC_ORGANIZATION_ID",
    "ANTHROPIC_SERVICE_ACCOUNT_ID",
    "ANTHROPIC_WORKSPACE_ID",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    // Claude Code: authentication handed over by a host, and bare mode.
    "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
    "CLAUDE_CODE_HOST_AUTH_ENV_VAR",
    "CLAUDE_CODE_HOST_CREDS_FILE",
    "CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH",
    "CLAUDE_CODE_SDK_HAS_OAUTH_REFRESH",
    "CLAUDE_CODE_SIMPLE",
    // Claude Code: endpoints and request content.
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AWS_BASE_URL",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_UNIX_SOCKET",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_BETAS",
    "CLAUDE_CODE_EXTRA_BODY",
    "CLAUDE_CODE_API_BASE_URL",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    // Codex.
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "CODEX_CONNECTORS_TOKEN",
    "OPENAI_FEDERATION_RULE_ID",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_IDENTITY_TOKEN_SOURCE",
    "OPENAI_BASE_URL",
    "OPENAI_ORGANIZATION",
    "OPENAI_PROJECT",
    "CODEX_AUTHAPI_BASE_URL",
    "CODEX_AGENT_IDENTITY_AUTHAPI_BASE_URL",
    "CODEX_APP_SERVER_CHATGPT_BASE_URL",
    "CODEX_APP_SERVER_LOGIN_ISSUER",
    "CODEX_APP_SERVER_LOGIN_CLIENT_ID",
    "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
    "CODEX_REVOKE_TOKEN_URL_OVERRIDE",
    // Antigravity and Pi's Google route.
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_CLOUD_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AGY_ADC_AUTH",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GENAI_USE_ENTERPRISE",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "JETSKI_OAUTH_TOKEN",
    "AGY_ACP_ENABLE_GATEWAY_AUTH",
    "AGY_LLM_GATEWAY_URL",
    "AGY_LLM_GATEWAY_API_KEY",
    "AGY_LLM_GATEWAY_HEADERS",
    "GOOGLE_GEMINI_BASE_URL",
    "GOOGLE_VERTEX_BASE_URL",
    "CLOUD_CODE_URL",
    "JETSKI_SERVICE_ENDPOINT_URL",
];

/// Always apply this after workflow overrides, including on login and preflight.
pub(crate) fn subscription_env(cmd: &mut Command) -> &mut Command {
    for key in BYPASS_KEYS {
        cmd.env_remove(key);
    }
    cmd
}

/// Variables the official clients find their saved login by. A workflow may set
/// them for its commands, never for a client.
const LOGIN_DIR_KEYS: [&str; 7] = [
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "CODEX_HOME",
    "HOME",
    "XDG_CONFIG_HOME",
    "USERPROFILE",
    "APPDATA",
];

/// What Weft itself inherited for each of them, `None` when unset.
pub(crate) fn inherited_login_dirs() -> impl Iterator<Item = (&'static str, Option<OsString>)> {
    LOGIN_DIR_KEYS
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
}

/// Environment of an official client: the workflow's `env`, except where the
/// login is found, and nothing that bypasses the subscription.
pub(crate) fn client_env(cmd: &mut Command, env: &BTreeMap<String, String>) {
    cmd.envs(env);
    for (key, value) in inherited_login_dirs() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
    subscription_env(cmd);
}

/// Bound probes so a stalled OAuth refresh cannot permanently lock the menu.
pub(crate) fn probe(cmd: &mut Command) -> Result<(ExitStatus, String)> {
    let (status, stdout, _) = probe_combined(cmd)?;
    Ok((status, stdout))
}

/// Like `probe`, also capturing stderr for CLIs that report status there.
pub(crate) fn probe_combined(cmd: &mut Command) -> Result<(ExitStatus, String, String)> {
    use std::io::Read;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut tree = Tree(
        cmd.stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    // Room for Codex's model catalog, which is close to 1 MiB.
    let mut stdout = tree.0.stdout.take().unwrap().take(4 * 1024 * 1024);
    let mut stderr = tree.0.stderr.take().unwrap().take(64 * 1024);
    let read_out = thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let read_err = thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).map(|_| text)
    });
    let started = Instant::now();
    loop {
        if let Some(status) = tree.0.try_wait()? {
            return Ok((
                status,
                read_out
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取认证输出失败"))??,
                read_err
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取认证错误输出失败"))??,
            ));
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20),
            "检查登录状态超时"
        );
        thread::sleep(Duration::from_millis(40));
    }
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
            #[cfg(unix)]
            {
                let _ = command("kill")
                    .args(["-9", &format!("-{}", self.0.id())])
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

/// How long an agent waits for one terminal command unless it asks for longer,
/// so that a command that hangs cannot use up the whole step.
pub(crate) const COMMAND_WAIT: Duration = Duration::from_secs(10 * 60);

/// When a run may no longer continue: the user stopped it or time ran out.
#[derive(Clone)]
pub(crate) struct Limit {
    pub cancel: Arc<AtomicBool>,
    pub timeout: Duration,
}
impl Limit {
    /// [`COMMAND_WAIT`], or all the time there is if that is less.
    pub(crate) fn command_wait(&self) -> Duration {
        COMMAND_WAIT.min(self.timeout)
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
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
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
    pub(crate) fn open(cmd: Command, dir: &Path, limit: Limit) -> Result<Self> {
        Self::open_inner(cmd, dir, None, limit)
    }

    /// Starts a headless one-shot CLI process, writes `stdin_payload` in a
    /// background thread (avoiding pipe deadlocks on large prompts), closes
    /// stdin, and streams stdout lines until EOF or cancellation.
    pub(crate) fn open_headless(
        cmd: Command,
        dir: &Path,
        stdin_payload: Option<String>,
        limit: Limit,
    ) -> Result<Self> {
        Self::open_inner(cmd, dir, stdin_payload, limit)
    }

    fn open_inner(
        mut cmd: Command,
        dir: &Path,
        stdin_payload: Option<String>,
        limit: Limit,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("无法启动执行器 {}", cmd.get_program().display()))?;
        let mut input = child.stdin.take();
        if let Some(payload) = stdin_payload
            && let Some(mut stdin) = input.take()
        {
            thread::spawn(move || {
                let _ = stdin.write_all(payload.as_bytes());
                let _ = stdin.flush();
            });
        }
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
                if s.len() > 8000 {
                    s.clear();
                }
                s.push_str(&line);
                s.push('\n');
            }
        });
        Ok(Self {
            input,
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
    pub(crate) fn next_line(&self) -> Result<Option<String>> {
        loop {
            self.limit.check(self.started)?;
            match self.lines.recv_timeout(Duration::from_millis(120)) {
                Ok(v) => {
                    let line = v?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    return Ok(Some(line));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }
    pub(crate) fn next(&self) -> Result<Value> {
        match self.next_line()? {
            Some(line) => serde_json::from_str(&line).context("执行器返回无效的 JSON 事件"),
            None => bail!("执行器提前退出。{}", self.stderr_summary()),
        }
    }
    pub(crate) fn wait_status(&mut self) -> Result<ExitStatus> {
        loop {
            if let Some(status) = self.child.0.try_wait()? {
                return Ok(status);
            }
            self.limit.check(self.started)?;
            thread::sleep(Duration::from_millis(40));
        }
    }
    pub(crate) fn stderr_summary(&self) -> String {
        self.diagnostic.lock().unwrap().trim().to_owned()
    }
}

/// Keep only Pi's incremental, displayable fields. RPC also includes cumulative
/// messages, provider metadata and signatures which do not belong in the log.
fn display_event(v: &Value) -> Option<(&'static str, Value)> {
    match v["type"].as_str()? {
        "message_update" => {
            let update = &v["assistantMessageEvent"];
            let delta = update["delta"].as_str().filter(|s| !s.is_empty())?;
            match update["type"].as_str()? {
                "text_delta" => Some(("text_delta", json!({"delta":delta}))),
                "thinking_delta" => Some(("thinking_delta", json!({"delta":delta}))),
                _ => None,
            }
        }
        "tool_execution_start" => Some((
            "tool_start",
            json!({
                "toolCallId":v["toolCallId"],"toolName":v["toolName"],"args":v["args"]
            }),
        )),
        "tool_execution_update" => Some((
            "tool_update",
            json!({
                "toolCallId":v["toolCallId"], "toolName":v["toolName"], "partialResult":v["partialResult"]
            }),
        )),
        "tool_execution_end" => Some((
            "tool_end",
            json!({
                "toolCallId":v["toolCallId"],"toolName":v["toolName"],"isError":v["isError"],"result":v["result"]
            }),
        )),
        "message_end" if v["message"]["role"] == "assistant" => {
            let m = &v["message"];
            Some((
                "message_end",
                json!({"stopReason":m["stopReason"],"error":m["errorMessage"],"usage":m["usage"]}),
            ))
        }
        _ => None,
    }
}

/// Sends one prompt over Pi's rpc protocol and returns the final reply once Pi
/// has settled. Model errors only appear in the event stream, so they are
/// turned into an error here. `observe` sees every event and can end the turn.
/// When the event is a dialog request from an extension, the text it returns is
/// the answer; without one the dialog is cancelled.
pub(crate) fn pi_turn(
    io: &mut Pipe,
    prompt: &str,
    emit: &dyn Fn(&str, Value) -> Result<()>,
    mut observe: impl FnMut(&Value) -> Result<Option<String>>,
) -> Result<String> {
    io.send(json!({"type":"prompt","message":prompt,"id":"turn"}))?;
    let mut answer = String::new();
    let mut failure = None;
    loop {
        let v = io.next()?;
        if let Some((kind, payload)) = display_event(&v) {
            emit(kind, payload)?;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_processes_lose_bypass_keys_even_after_workflow_overrides() -> Result<()> {
        let keys = BYPASS_KEYS;
        let env = keys.iter().map(|&k| (k.to_owned(), "test".to_owned())).collect();
        for cmd in [packaged("pi")?, packaged_with_env("pi", &env)?] {
            for key in keys {
                assert!(
                    cmd.get_envs()
                        .any(|(name, value)| name == *key && value.is_none())
                );
            }
        }
        Ok(())
    }
}
