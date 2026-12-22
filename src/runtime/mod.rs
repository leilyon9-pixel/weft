//! Official CLI headless executors (Claude Code, Codex CLI, Antigravity CLI)
//! plus transitional Pi 1.6.1 compatibility during the v0.2 migration.

mod claude;
mod codex;
pub mod effort;
pub(crate) mod executor;
mod gemini;
pub(crate) mod tools;

use crate::{
    auth::{self, AccountSummary, AuthStatus, Provider},
    runner::{packaged, pi_profile, probe},
};
use anyhow::{Context, Result, bail, ensure};
use executor::ExecutorKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, process::Command, sync::OnceLock};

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
    /// The installed CLI's `--version` output.
    fn version_output(&self) -> Result<String>;
}

/// The first token that looks like a version number, e.g. `2.1.332` from
/// `2.1.332 (Claude Code)` or `0.172.0` from `codex-cli 0.172.0`.
fn parse_version(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .map(|token| token.trim_start_matches('v'))
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()) && token.contains('.'))
        .map(str::to_owned)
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
    pub read_only: Support,
    pub commands: Support,
    pub structured_delivery: Support,
    pub cancel: Support,
    pub usage_events: Support,
    pub rate_limit: Support,
    pub login_expired: Support,
    pub extra_usage: Support,
    /// The real-account record behind every `Verified` above, if any.
    pub record: Option<Record>,
}

/// One real-account verification of a CLI version (`src/runtime/verified.json`).
/// Only what a record lists, for the exact installed version, shows as verified.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub runtime: String,
    pub version: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Field names of `Capabilities` that passed, e.g. `structured_delivery`.
    pub items: Vec<String>,
    /// Where the evidence is kept.
    pub evidence: String,
}

const RECORDS: &str = include_str!("verified.json");

impl Capabilities {
    /// Every capability: record name, label and level. The only list of them.
    fn items(&mut self) -> [(&'static str, &'static str, &mut Support); 11] {
        [
            ("text", "文本", &mut self.text),
            ("image", "图片", &mut self.image),
            ("tools", "工具", &mut self.tools),
            ("read_only", "只读", &mut self.read_only),
            ("commands", "命令", &mut self.commands),
            ("structured_delivery", "交付", &mut self.structured_delivery),
            ("cancel", "取消", &mut self.cancel),
            ("usage_events", "用量", &mut self.usage_events),
            ("rate_limit", "限流", &mut self.rate_limit),
            ("login_expired", "登录过期", &mut self.login_expired),
            ("extra_usage", "额外用量", &mut self.extra_usage),
        ]
    }

    pub fn summary(&self) -> String {
        let mut unsupported = Vec::new();
        let mut untested = Vec::new();
        for (_, name, level) in self.clone().items() {
            match *level {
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

/// What the default official CLI for `provider` can do on this machine.
pub fn capabilities(provider: Provider) -> Capabilities {
    let kind = match provider {
        Provider::Claude => ExecutorKind::Claude,
        Provider::Gpt => ExecutorKind::Codex,
        Provider::Gemini => ExecutorKind::Agy,
    };
    kind_capabilities(kind, provider)
}

/// What the runtime a node's `executor` and `model` actually resolve to can do.
pub fn executor_capabilities(executor: &str, model: &str) -> Result<Option<Capabilities>> {
    let (kind, _) = executor::resolve(executor, model)?;
    let prefix = model.split('/').next().unwrap_or_default();
    Ok(Provider::from_model_prefix(prefix).map(|provider| kind_capabilities(kind, provider)))
}

fn kind_capabilities(kind: ExecutorKind, provider: Provider) -> Capabilities {
    let records: Vec<Record> = serde_json::from_str(RECORDS).unwrap_or_default();
    capabilities_for(kind, provider, &records, || installed_version(kind))
}

/// Asks the CLI only once per process; the model picker redraws every frame.
fn installed_version(kind: ExecutorKind) -> Option<String> {
    static CACHE: [OnceLock<Option<String>>; 4] = [const { OnceLock::new() }; 4];
    let (slot, adapter): (usize, Box<dyn RuntimeAdapter>) = match kind {
        ExecutorKind::Claude => (0, adapter(Provider::Claude)),
        ExecutorKind::Codex => (1, adapter(Provider::Gpt)),
        ExecutorKind::Agy => (2, adapter(Provider::Gemini)),
        ExecutorKind::Pi => (3, pi_adapter(Provider::Claude)),
    };
    CACHE[slot]
        .get_or_init(|| parse_version(&adapter.version_output().ok()?))
        .clone()
}

/// Untested unless a record for the exact installed version says otherwise.
/// `installed` runs only when some record names this runtime.
fn capabilities_for(
    kind: ExecutorKind,
    provider: Provider,
    records: &[Record],
    installed: impl FnOnce() -> Option<String>,
) -> Capabilities {
    let (runtime, route, image) = match kind {
        ExecutorKind::Claude => ("claude-cli", "claude --print (Claude OAuth)", Support::Declared),
        ExecutorKind::Codex => ("codex-cli", "codex exec (ChatGPT OAuth)", Support::Declared),
        ExecutorKind::Agy => ("antigravity-cli", "agy stream-json (Google OAuth)", Support::Untested),
        ExecutorKind::Pi => ("pi", "pi --mode rpc (订阅 OAuth)", Support::Untested),
    };
    let mut caps = Capabilities {
        provider,
        runtime,
        route,
        text: Support::Untested,
        image,
        tools: Support::Untested,
        read_only: Support::Untested,
        commands: Support::Untested,
        structured_delivery: Support::Untested,
        cancel: Support::Untested,
        usage_events: Support::Untested,
        rate_limit: Support::Untested,
        login_expired: Support::Untested,
        // `codex exec --json` reports no quota, so Weft cannot break the circuit.
        extra_usage: match kind {
            ExecutorKind::Codex => Support::Unsupported,
            _ => Support::Untested,
        },
        record: None,
    };
    if !records.iter().any(|r| r.runtime == runtime) {
        return caps;
    }
    let Some(version) = installed() else {
        return caps;
    };
    let Some(record) = records
        .iter()
        .filter(|r| r.runtime == runtime && r.version == version)
        .max_by(|a, b| a.date.cmp(&b.date))
    else {
        return caps;
    };
    for name in &record.items {
        if let Some((_, _, item)) = caps.items().into_iter().find(|(key, ..)| key == name) {
            *item = Support::Verified;
        }
    }
    caps.record = Some(record.clone());
    caps
}

/// The official CLI Weft would start, for the real-account tests.
pub fn cli_path(provider: Provider) -> Result<std::path::PathBuf> {
    match provider {
        Provider::Claude => claude::locate(),
        Provider::Gpt => codex::locate(),
        Provider::Gemini => bail!("真实账号测试不含 Gemini"),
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

    fn version_output(&self) -> Result<String> {
        Ok(probe(packaged("pi")?.arg("--version"))?.1)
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

    fn record(version: &str) -> Record {
        Record {
            runtime: "claude-cli".into(),
            version: version.into(),
            date: "2026-12-22".into(),
            items: vec!["text".into(), "structured_delivery".into()],
            evidence: "test".into(),
        }
    }

    #[test]
    fn verified_only_with_a_record_for_the_installed_version() {
        let records = [record("2.1.332")];
        let caps = capabilities_for(ExecutorKind::Claude, Provider::Claude, &records, || {
            Some("2.1.332".into())
        });
        assert_eq!(caps.text, Support::Verified);
        assert_eq!(caps.structured_delivery, Support::Verified);
        assert_eq!(caps.tools, Support::Untested);
        assert_eq!(caps.image, Support::Declared);
        assert_eq!(caps.record.as_ref().map(|r| r.date.as_str()), Some("2026-12-22"));
    }

    #[test]
    fn untested_without_a_record() {
        let caps = capabilities_for(ExecutorKind::Codex, Provider::Gpt, &[record("2.1.332")], || {
            panic!("no codex record, so the CLI must not be asked")
        });
        assert_eq!(caps.runtime, "codex-cli");
        assert_eq!(caps.text, Support::Untested);
        assert_eq!(caps.usage_events, Support::Untested);
        assert!(caps.record.is_none());
    }

    #[test]
    fn untested_when_the_installed_version_differs() {
        let records = [record("2.1.332")];
        for installed in [Some("2.1.400".to_owned()), None] {
            let caps =
                capabilities_for(ExecutorKind::Claude, Provider::Claude, &records, || installed);
            assert_eq!(caps.text, Support::Untested);
            assert!(caps.record.is_none());
        }
    }

    #[test]
    fn records_file_parses_and_pi_reports_itself() -> Result<()> {
        let records: Vec<Record> = serde_json::from_str(RECORDS)?;
        assert!(records.iter().all(|r| r.date.len() == 10 && !r.version.is_empty()));
        // An unknown item name would be ignored silently.
        let mut caps = capabilities_for(ExecutorKind::Codex, Provider::Gpt, &[], || None);
        assert_eq!(caps.extra_usage, Support::Unsupported);
        let names: Vec<&str> = caps.items().into_iter().map(|(name, ..)| name).collect();
        for item in records.iter().flat_map(|r| &r.items) {
            assert!(names.contains(&item.as_str()), "verified.json 里的未知能力项 {item}");
        }
        let json = serde_json::to_value(&caps)?;
        let mut serialized: Vec<&str> = json
            .as_object()
            .context("对象")?
            .keys()
            .map(String::as_str)
            .filter(|key| !["provider", "runtime", "route", "record"].contains(key))
            .collect();
        let mut listed = names.clone();
        serialized.sort_unstable();
        listed.sort_unstable();
        assert_eq!(serialized, listed, "能力结构与能力表不一致");
        let runtime = |executor, model| {
            executor_capabilities(executor, model).map(|caps| caps.map(|caps| caps.runtime))
        };
        assert_eq!(runtime("pi", "anthropic/claude-test")?, Some("pi"));
        assert_eq!(runtime("auto", "anthropic/claude-test")?, Some("claude-cli"));
        assert_eq!(runtime("auto", "openai-codex/gpt-test")?, Some("codex-cli"));
        assert_eq!(runtime("pi", "local/scripted")?, None);
        assert_eq!(parse_version("2.1.332 (Claude Code)").as_deref(), Some("2.1.332"));
        assert_eq!(parse_version("codex-cli 0.172.0").as_deref(), Some("0.172.0"));
        Ok(())
    }
}
