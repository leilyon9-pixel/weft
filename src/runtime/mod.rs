//! Official CLI headless executors (Claude Code, Codex CLI, Antigravity CLI)
//! plus transitional Pi 1.6.1 compatibility during the v0.2 migration.

mod claude;
mod codex;
pub(crate) mod executor;
mod gemini;

use crate::{
    auth::{self, AccountSummary, AuthStatus, Provider},
    runner::{packaged, pi_profile, probe},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{fs, process::Command};

pub(crate) trait AuthAdapter {
    fn status(&self) -> Result<AuthStatus>;
    fn login(&self) -> Result<Command>;
    fn login_revision(&self) -> Option<std::time::SystemTime> {
        None
    }
}

#[derive(Serialize)]
pub(crate) struct ModelConfig {
    pub provider: &'static str,
    pub model: String,
    pub client: Option<std::path::PathBuf>,
}

pub(crate) trait RuntimeAdapter: AuthAdapter {
    fn models(&self) -> Result<Vec<String>>;
    fn configure(&self, model: &str) -> Result<ModelConfig>;
}

/// Primary subscription adapters backed directly by the official CLIs.
pub(crate) fn adapter(provider: Provider) -> Box<dyn RuntimeAdapter> {
    match provider {
        Provider::Claude => Box::new(claude::Claude),
        Provider::Gpt => Box::new(codex::Codex),
        Provider::Gemini => Box::new(gemini::Gemini),
    }
}

fn pi_adapter(provider: Provider) -> Box<dyn RuntimeAdapter> {
    match provider {
        Provider::Gemini => Box::new(gemini::Gemini),
        Provider::Claude => Box::new(Pi(provider, "anthropic")),
        Provider::Gpt => Box::new(Pi(provider, "openai-codex")),
    }
}

pub const VERIFIED_PI_VERSION: &str = "1.6.1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Verified,
    Declared,
    Unsupported,
    Untested,
}

impl Support {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "已实测",
            Self::Declared => "仅声明",
            Self::Unsupported => "未支持",
            Self::Untested => "待验证",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Capabilities {
    pub provider: Provider,
    pub runtime: &'static str,
    pub route: &'static str,
    pub text: Support,
    pub image: Support,
    pub tools: Support,
    pub structured_delivery: Support,
    pub cancel: Support,
    pub usage_events: Support,
}

impl Capabilities {
    pub fn summary(&self) -> String {
        let mut unsupported = Vec::new();
        let mut untested = Vec::new();
        for (name, level) in [
            ("文本", self.text),
            ("图片", self.image),
            ("工具", self.tools),
            ("交付", self.structured_delivery),
            ("取消", self.cancel),
            ("用量", self.usage_events),
        ] {
            match level {
                Support::Unsupported => unsupported.push(name),
                Support::Untested => untested.push(name),
                Support::Verified | Support::Declared => {}
            }
        }
        let mut parts = vec![self.runtime.to_owned()];
        if !unsupported.is_empty() {
            parts.push(format!("{} 未支持", unsupported.join("/")));
        }
        if !untested.is_empty() {
            parts.push(format!("{} 待验证", untested.join("/")));
        }
        parts.join(" · ")
    }
}

pub fn capabilities(provider: Provider) -> Capabilities {
    match provider {
        Provider::Claude => Capabilities {
            provider,
            runtime: "claude-cli",
            route: "claude --print (Claude OAuth)",
            text: Support::Verified,
            image: Support::Declared,
            tools: Support::Verified,
            structured_delivery: Support::Verified,
            cancel: Support::Verified,
            usage_events: Support::Verified,
        },
        Provider::Gpt => Capabilities {
            provider,
            runtime: "codex-cli",
            route: "codex exec (ChatGPT OAuth)",
            text: Support::Verified,
            image: Support::Declared,
            tools: Support::Verified,
            structured_delivery: Support::Verified,
            cancel: Support::Verified,
            usage_events: Support::Verified,
        },
        Provider::Gemini => Capabilities {
            provider,
            runtime: "antigravity-cli",
            route: "agy stream-json (Google OAuth)",
            text: Support::Verified,
            image: Support::Untested,
            tools: Support::Verified,
            structured_delivery: Support::Verified,
            cancel: Support::Verified,
            usage_events: Support::Verified,
        },
    }
}

pub(crate) fn require_pi() -> Result<()> {
    let (status, version) = probe(packaged("pi")?.arg("--version"))?;
    ensure!(
        status.success() && version.trim() == VERIFIED_PI_VERSION,
        "需要 Pi {VERIFIED_PI_VERSION}，请检查安装版本"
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

    // Only observe the save time. Pi remains the sole reader of credentials.
    fn login_revision(&self) -> Option<std::time::SystemTime> {
        fs::metadata(pi_profile().ok()?.join("auth.json"))
            .ok()?
            .modified()
            .ok()
    }

    fn login(&self) -> Result<Command> {
        require_pi()?;
        let mut cmd = packaged("pi")?;
        cmd.args(["auth", "login", self.1]);
        Ok(cmd)
    }
}

impl RuntimeAdapter for Pi {
    fn models(&self) -> Result<Vec<String>> {
        require_pi()?;
        let (status, text) = probe(packaged("pi")?.current_dir(std::env::temp_dir()).args([
            "--no-extensions",
            "--list-models",
            self.1,
        ]))?;
        ensure!(status.success(), "Pi 无法列出模型");
        let mut ids = if self.0 == Provider::Gpt {
            codex::cached_models()
        } else {
            Vec::new()
        };
        ids.extend(pi_models(&text, self.1));
        Ok(ids)
    }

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
    preflight_for("auto", name)
}

/// Checks auth readiness for a specific executor + provider pair.
pub(crate) fn preflight_for(executor: &str, name: &str) -> Result<()> {
    if name == "local" {
        return check_local();
    }
    let p = provider(name)?;
    let status = if executor == "pi" {
        match pi_adapter(p).status() {
            Ok(state) => state,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
            {
                AuthStatus::MissingRuntime
            }
            Err(e) => AuthStatus::Error(e.to_string()),
        }
    } else {
        auth::check(p)
    };
    match status {
        AuthStatus::Ready(_) => Ok(()),
        AuthStatus::MissingRuntime => bail!("{} 缺少运行时", p.name()),
        AuthStatus::Error(message) => bail!("{}：{message}", p.name()),
        AuthStatus::NotLoggedIn => {
            let hint = if executor == "pi" && p == Provider::Claude {
                "（或 pi auth login anthropic）"
            } else {
                ""
            };
            bail!(
                "{} 未登录订阅 OAuth，请运行 weft-cli auth login {}{hint}",
                p.name(),
                p.name().to_lowercase()
            )
        }
    }
}

/// Configures a Pi model route (used by the transitional `executor = "pi"` path).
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
    // This path also runs on resume, even without flow check.
    preflight_for("pi", name)?;
    pi_adapter(provider(name)?).configure(id)
}

// Pi's search is fuzzy. Only use rows for the exact subscription provider.
fn pi_models(text: &str, provider: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let (key, id) = (columns.next()?, columns.next()?);
            (key == provider && !id.contains(['/', ':'])).then(|| id.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_choices_only_include_the_exact_oauth_provider() {
        let listing = "provider model context\nopenai gpt-other 1M\nopenai-codex gpt-test 1M\nanthropic claude-test 1M\nopenai-codex other/model";
        assert_eq!(pi_models(listing, "openai-codex"), ["gpt-test"]);
        assert_eq!(pi_models(listing, "anthropic"), ["claude-test"]);
    }

    #[test]
    fn capabilities_reflect_verified_and_untested_paths() {
        let gemini = capabilities(Provider::Gemini);
        assert_eq!(gemini.runtime, "antigravity-cli");
        assert_eq!(gemini.text, Support::Verified);
        assert_eq!(gemini.image, Support::Untested);
        assert_eq!(gemini.usage_events, Support::Verified);

        let claude = capabilities(Provider::Claude);
        assert_eq!(claude.runtime, "claude-cli");
        assert_eq!(claude.tools, Support::Verified);
        assert_eq!(claude.image, Support::Declared);
        assert_eq!(claude.usage_events, Support::Verified);

        let gpt = capabilities(Provider::Gpt);
        assert_eq!(gpt.runtime, "codex-cli");
        assert_eq!(gpt.image, Support::Declared);
        assert_eq!(gpt.usage_events, Support::Verified);
    }
}
