//! Pi owns the tool loop for every node. Gemini inference is delegated to Google's CLI.
mod gemini;

use crate::{
    auth::{self, AccountSummary, AuthStatus, Provider},
    runner::{packaged, pi_profile, probe},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

pub(crate) trait AuthAdapter {
    fn status(&self) -> Result<AuthStatus>;
    fn login(&self) -> Result<Command>;
}

#[derive(Serialize)]
pub(crate) struct ModelConfig {
    pub provider: &'static str,
    pub model: String,
    pub client: Option<PathBuf>,
}

pub(crate) trait RuntimeAdapter: AuthAdapter {
    fn configure(&self, model: &str) -> Result<ModelConfig>;
}

pub(crate) fn adapter(provider: Provider) -> Box<dyn RuntimeAdapter> {
    match provider {
        Provider::Gemini => Box::new(gemini::Gemini),
        Provider::Claude => Box::new(Pi(provider, "anthropic")),
        Provider::Gpt => Box::new(Pi(provider, "openai-codex")),
    }
}

pub(crate) fn require_pi() -> Result<()> {
    let (status, version) = probe(packaged("pi")?.arg("--version"))?;
    ensure!(
        status.success() && version.trim() == "1.6.1",
        "需要 Pi 1.6.1，请检查安装版本"
    );
    Ok(())
}

struct Pi(Provider, &'static str);

impl AuthAdapter for Pi {
    fn status(&self) -> Result<AuthStatus> {
        require_pi()?;
        let (exit, text) =
            probe(packaged("pi")?.args(["auth", "check", "--provider", self.1, "--json"]))?;
        let result: Value = serde_json::from_str(&text).context("Pi 认证状态格式错误")?;
        ensure!(result["provider"] == self.1, "Pi 返回了其他提供方的状态");
        match result["status"].as_str() {
            Some("ready") if exit.success() && result["authType"] == "oauth" => {
                Ok(AuthStatus::Ready(AccountSummary {
                    mode: self.0.mode(),
                    runtime: self.1,
                }))
            }
            Some("not_ready") | Some("ready") => Ok(AuthStatus::NotLoggedIn),
            _ => bail!("Pi 无法验证 OAuth 凭据，请重新登录"),
        }
    }

    fn login(&self) -> Result<Command> {
        require_pi()?;
        let mut cmd = packaged("pi")?;
        cmd.args(["auth", "login", self.1]);
        Ok(cmd)
    }
}

impl RuntimeAdapter for Pi {
    fn configure(&self, model: &str) -> Result<ModelConfig> {
        Ok(ModelConfig {
            provider: self.1,
            model: model.into(),
            client: None,
        })
    }
}

pub(crate) fn validate_gemini(name: &str) -> Result<()> {
    gemini::validate(name)
}

pub(crate) fn provider(name: &str) -> Result<Provider> {
    match name {
        "anthropic" | "claude" => Ok(Provider::Claude),
        "openai" | "openai-codex" | "gpt" => Ok(Provider::Gpt),
        "gemini" | "google" | "google-gemini-cli" => Ok(Provider::Gemini),
        _ => bail!("未适配 {name} 的订阅 OAuth，已拒绝运行"),
    }
}

// The existing offline test harness uses a scripted loopback server only.
fn check_local() -> Result<()> {
    let models: Value = serde_json::from_slice(&fs::read(pi_profile()?.join("models.json"))?)?;
    let base = models["providers"]["local"]["baseUrl"]
        .as_str()
        .unwrap_or_default();
    ensure!(
        base.strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.parse::<u16>().ok())
            .is_some(),
        "local 仅允许回环地址的离线模型"
    );
    Ok(())
}

pub(crate) fn preflight(name: &str) -> Result<()> {
    if name == "local" {
        return check_local();
    }
    let p = provider(name)?;
    match auth::check(p) {
        AuthStatus::Ready(_) => Ok(()),
        AuthStatus::MissingRuntime => bail!("{} 缺少运行时", p.name()),
        AuthStatus::Error(message) => bail!("{}：{message}", p.name()),
        AuthStatus::NotLoggedIn => {
            let hint = if p == Provider::Claude {
                "（或 pi auth login anthropic）"
            } else {
                ""
            };
            bail!(
                "{} 未登录订阅 OAuth，请运行 pinode-cli auth login {}{hint}",
                p.name(),
                p.name().to_lowercase()
            )
        }
    }
}

pub(crate) fn configure(model: &str) -> Result<ModelConfig> {
    let (name, id) = model.split_once('/').context("缺少模型提供方")?;
    ensure!(!id.is_empty() && !id.contains(['/', ':']), "模型 ID 无效");
    if name == "local" {
        check_local()?;
        return Ok(ModelConfig {
            provider: "local",
            model: id.into(),
            client: None,
        });
    }
    // This path also runs on resume and dispatch, even without flow check.
    preflight(name)?;
    adapter(provider(name)?).configure(id)
}
