//! Shared subscription status. Credentials stay in the official clients.
use crate::runtime;
use anyhow::{Result, bail, ensure};
use serde::Serialize;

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

pub fn status_all() -> Vec<Connection> {
    Provider::ALL
        .into_iter()
        .map(|provider| Connection {
            provider,
            state: check(provider),
        })
        .collect()
}

/// Run on a background thread in the desktop. A successful exit alone is not proof of OAuth.
pub fn launch_login(provider: Provider) -> Result<Connection> {
    let cmd = runtime::adapter(provider).login()?;
    #[cfg(windows)]
    let exit = {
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
        launcher.env("PINODE_LOGIN_EXE", cmd.get_program())
            .env("PINODE_LOGIN_ARGS", args)
            .current_dir(std::env::temp_dir())
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; $p=Start-Process -FilePath $env:PINODE_LOGIN_EXE -ArgumentList $env:PINODE_LOGIN_ARGS -WindowStyle Normal -PassThru; $p.WaitForExit(); exit $p.ExitCode"])
            .status()?
    };
    #[cfg(not(windows))]
    let exit = {
        let mut cmd = cmd;
        cmd.stdout(std::process::Stdio::from(std::io::stderr()))
            .status()?
    };
    ensure!(exit.success(), "{} 登录已取消或未完成", provider.name());
    let state = check(provider);
    ensure!(
        matches!(state, AuthStatus::Ready(_)),
        "{} 登录后未通过 OAuth 复检",
        provider.name()
    );
    Ok(Connection { provider, state })
}
