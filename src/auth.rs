//! Shared subscription status. Credentials stay in the official clients.
use crate::runtime;
pub use crate::runtime::{
    Capabilities, Record, Support, VERIFIED_PI_VERSION, capabilities, executor_capabilities,
};
use anyhow::{Result, bail, ensure};
use serde::Serialize;
use std::{
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Gpt,
    Gemini,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Gpt, Self::Gemini];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Gpt => "GPT",
            Self::Gemini => "Gemini",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "claude" => Ok(Self::Claude),
            "gpt" => Ok(Self::Gpt),
            "gemini" => Ok(Self::Gemini),
            _ => bail!("请选择 claude、gpt 或 gemini"),
        }
    }

    pub fn model_prefix(self) -> &'static str {
        match self {
            Self::Claude => "anthropic",
            Self::Gpt => "openai-codex",
            Self::Gemini => "google",
        }
    }

    pub fn from_model_prefix(prefix: &str) -> Option<Self> {
        runtime::provider(prefix).ok()
    }

    /// The provider whose sign-in a failed turn says is missing or over.
    pub fn to_sign_in(error: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| {
            ["未登录订阅", "订阅登录已失效"]
                .iter()
                .any(|why| error.contains(&format!("{} {why}", p.name())))
        })
    }

    pub fn mode(self) -> &'static str {
        match self {
            Self::Claude => "Claude OAuth",
            Self::Gpt => "ChatGPT OAuth",
            Self::Gemini => "Google OAuth",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AccountSummary {
    pub mode: &'static str,
    pub runtime: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum AuthStatus {
    Ready(AccountSummary),
    NotLoggedIn,
    MissingRuntime,
    Error(String),
}

impl AuthStatus {
    pub fn label(&self) -> &str {
        match self {
            Self::Ready(_) => "已连接",
            Self::NotLoggedIn => "未登录",
            Self::MissingRuntime => "缺少运行时",
            Self::Error(_) => "检查失败",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Connection {
    pub provider: Provider,
    #[serde(flatten)]
    pub state: AuthStatus,
    pub capabilities: Capabilities,
}

impl Connection {
    pub fn new(provider: Provider, state: AuthStatus) -> Self {
        Self {
            capabilities: capabilities(provider),
            provider,
            state,
        }
    }
}

pub fn check(provider: Provider) -> AuthStatus {
    match runtime::adapter(provider).status() {
        Ok(state) => state,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
        {
            AuthStatus::MissingRuntime
        }
        Err(e) => AuthStatus::Error(e.to_string()),
    }
}

/// Model IDs for the provider selector. Execution still checks OAuth separately.
pub fn models(provider: Provider) -> Result<Vec<String>> {
    let mut ids = runtime::adapter(provider).models()?;
    let mut seen = std::collections::BTreeSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ensure!(
        !ids.is_empty(),
        "{} 未返回可选模型，请检查订阅连接",
        provider.name()
    );
    Ok(ids)
}

pub fn status_all() -> Vec<Connection> {
    Provider::ALL
        .into_iter()
        .map(|provider| Connection::new(provider, check(provider)))
        .collect()
}

fn spawn_login(cmd: Command) -> Result<Child> {
    #[cfg(windows)]
    let child = {
        // CREATE_NEW_CONSOLE alone can inherit pipes from CLI --json. ShellExecute
        // gives the login program its own TTY, including when launched from egui.
        let mut launcher = crate::sys::command("powershell.exe");
        for (key, value) in cmd.get_envs() {
            if let Some(value) = value {
                launcher.env(key, value);
            } else {
                launcher.env_remove(key);
            }
        }
        let args = cmd
            .get_args()
            .map(|s| format!("\"{}\"", s.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ");
        // A lingering login must not hold a CLI caller's output pipes open.
        launcher.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .env("WEFT_LOGIN_EXE", cmd.get_program())
            .env("WEFT_LOGIN_ARGS", args)
            .current_dir(std::env::temp_dir())
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; $p=Start-Process -FilePath $env:WEFT_LOGIN_EXE -ArgumentList $env:WEFT_LOGIN_ARGS -WindowStyle Normal -PassThru; $p.WaitForExit(); exit $p.ExitCode"])
            .spawn()?
    };
    #[cfg(not(windows))]
    let child = {
        let mut cmd = cmd;
        cmd.stdout(Stdio::from(std::io::stderr())).spawn()?
    };
    Ok(child)
}

/// The browser can keep Pi's callback socket open after credentials are saved.
/// Wait for process exit separately so the desktop can publish a verified login.
pub fn launch_login(provider: Provider) -> Result<Connection> {
    let adapter = runtime::adapter(provider);
    let cmd = adapter.login()?;
    let already_connected = matches!(check(provider), AuthStatus::Ready(_));
    let previous = adapter.login_revision();
    let mut child = spawn_login(cmd)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait().map(|status| status.success()));
    });
    let start = Instant::now();
    wait_for_oauth(
        provider,
        already_connected,
        || {
            adapter
                .login_revision()
                .is_some_and(|stamp| Some(stamp) != previous)
        },
        || check(provider),
        || {
            ensure!(
                start.elapsed() < Duration::from_secs(900),
                "登录超时，请刷新连接状态"
            );
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(exit) => Ok(Some(exit?)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => bail!("登录进程监测中断"),
            }
        },
    )
}

fn wait_for_oauth(
    provider: Provider,
    mut already_connected: bool,
    changed: impl Fn() -> bool,
    mut probe: impl FnMut() -> AuthStatus,
    mut next_exit: impl FnMut() -> Result<Option<bool>>,
) -> Result<Connection> {
    loop {
        let exit = next_exit()?;
        ensure!(
            exit != Some(false),
            "{} 登录已取消或未完成",
            provider.name()
        );
        // Sample the revision *before* probing so an old result cannot confirm a new save.
        let fresh = exit.is_some() || !already_connected || changed();
        if !fresh && matches!(provider, Provider::Gpt | Provider::Claude) {
            continue;
        }
        let state = probe();
        if fresh && matches!(state, AuthStatus::Ready(_)) {
            return Ok(Connection::new(provider, state));
        }
        if matches!(state, AuthStatus::NotLoggedIn) {
            already_connected = false;
        }
        ensure!(
            exit.is_none(),
            "{} 登录后未通过 OAuth 复检",
            provider.name()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> AuthStatus {
        AuthStatus::Ready(AccountSummary {
            mode: Provider::Gpt.mode(),
            runtime: "openai-codex",
        })
    }

    #[test]
    fn oauth_becomes_ready_while_the_login_process_is_still_running() -> Result<()> {
        let mut states = [
            AuthStatus::NotLoggedIn,
            AuthStatus::Error("暂不可用".into()),
            ready(),
        ]
        .into_iter();
        let row = wait_for_oauth(
            Provider::Gpt,
            false,
            || false,
            || states.next().expect("must stop probing once ready"),
            || Ok(None),
        )?;
        assert!(matches!(row.state, AuthStatus::Ready(_)));
        assert!(states.next().is_none());
        Ok(())
    }

    #[test]
    fn relogin_waits_for_a_new_save_and_verifies_oauth_before_exit() -> Result<()> {
        let tick = std::cell::Cell::new(0);
        let mut states = [AuthStatus::NotLoggedIn, ready()].into_iter();
        let row = wait_for_oauth(
            Provider::Gpt,
            true,
            || tick.get() >= 2,
            || states.next().unwrap(),
            || {
                tick.set(tick.get() + 1);
                assert!(tick.get() <= 3);
                Ok(None)
            },
        )?;
        assert_eq!(tick.get(), 3);
        assert!(matches!(row.state, AuthStatus::Ready(_)));
        Ok(())
    }

    #[test]
    fn a_failed_turn_names_the_provider_to_sign_in_to() {
        for (error, provider) in [
            ("Claude 未登录订阅 OAuth，请运行 weft-cli auth login claude", Some(Provider::Claude)),
            ("GPT 订阅登录已失效，请重新运行 auth login 后继续：401", Some(Provider::Gpt)),
            ("GPT 执行失败：连接中断", None),
        ] {
            assert_eq!(Provider::to_sign_in(error), provider, "{error}");
        }
    }

    #[test]
    fn cancellation_and_exit_without_oauth_are_not_success() {
        let cancelled = wait_for_oauth(Provider::Gpt, true, || false, ready, || Ok(Some(false)));
        assert!(cancelled.unwrap_err().to_string().contains("取消"));
        let no_oauth = wait_for_oauth(
            Provider::Gpt,
            false,
            || true,
            || AuthStatus::NotLoggedIn,
            || Ok(Some(true)),
        );
        assert!(no_oauth.unwrap_err().to_string().contains("复检"));
    }
}
