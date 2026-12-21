use super::{AccountSummary, AuthAdapter, AuthStatus, ModelConfig, Provider, RuntimeAdapter};
use crate::{
    runner::{probe, subscription_env},
    sys::{command, data_dir},
};
use anyhow::{Result, bail, ensure};
use std::{path::PathBuf, process::Command};

pub(super) struct Gemini;

fn client() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WEFT_AGY") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "WEFT_AGY 需要绝对路径");
        return Ok(path);
    }
    let runtime = data_dir()?.join("runtime/antigravity/antigravity.exe");
    if runtime.is_file() {
        return Ok(runtime);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let path = PathBuf::from(local).join("agy/bin/agy.exe");
        if path.is_file() {
            return Ok(path);
        }
    }
    Ok("agy".into())
}

fn agy() -> Result<Command> {
    let path = client()?;
    let mut cmd = if path.extension().is_some_and(|e| e == "mjs") {
        let mut cmd = command("node");
        cmd.arg(path);
        cmd
    } else {
        command(path)
    };
    subscription_env(&mut cmd).current_dir(std::env::temp_dir());
    Ok(cmd)
}

// Old clients can treat an unknown subcommand as a model prompt.
fn require_login_command() -> Result<()> {
    let (exit, version) = probe(agy()?.arg("--version"))?;
    let version = version
        .trim()
        .split('.')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(
        exit.success() && version.as_slice() >= &[1, 5, 32],
        "请更新 Antigravity CLI 至 1.5.32 或更高版本"
    );
    Ok(())
}

impl AuthAdapter for Gemini {
    fn status(&self) -> Result<AuthStatus> {
        require_login_command()?;
        let (status, text) = probe(agy()?.args(["login", "--status"]))?;
        if status.success() {
            ensure!(
                text.trim().ends_with("(Google OAuth)."),
                "未确认 Google OAuth，已禁用 Gemini"
            );
            Ok(AuthStatus::Ready(AccountSummary {
                mode: Provider::Gemini.mode(),
                runtime: "Antigravity CLI",
            }))
        } else if status.code() == Some(1) {
            Ok(AuthStatus::NotLoggedIn)
        } else {
            bail!("请检查 Antigravity CLI 是否支持 login --status")
        }
    }

    fn login(&self) -> Result<Command> {
        require_login_command()?;
        let mut cmd = agy()?;
        cmd.arg("login");
        Ok(cmd)
    }
}

impl RuntimeAdapter for Gemini {
    fn models(&self) -> Result<Vec<String>> {
        ensure!(
            matches!(self.status()?, AuthStatus::Ready(_)),
            "请先连接 Gemini 的 Google OAuth"
        );
        let (status, text) = probe(agy()?.arg("models"))?;
        ensure!(status.success(), "Antigravity 无法列出模型");
        Ok(text
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|id| validate(id).is_ok())
            .map(str::to_owned)
            .collect())
    }

    fn configure(&self, model: &str) -> Result<ModelConfig> {
        validate(model)?;
        Ok(ModelConfig {
            provider: "weft-gemini",
            model: model.into(),
            client: Some(client()?),
        })
    }
}

pub(super) fn validate(model: &str) -> Result<()> {
    ensure!(
        model.starts_with("gemini-")
            && model.len() > "gemini-".len()
            && model
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')),
        "请使用 agy models 列出的 Gemini 模型 ID"
    );
    Ok(())
}
