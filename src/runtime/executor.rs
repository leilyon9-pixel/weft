//! Unified headless executor abstractions shared by Claude, Codex and Antigravity CLIs.

use super::{Provider, claude, codex, gemini, tools};
use crate::runner::{BILLING_KEYS, Limit};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExecutorKind {
    Claude,
    Codex,
    Agy,
    Pi,
}

impl ExecutorKind {
    pub(crate) fn parse_supported(name: &str) -> bool {
        matches!(name, "auto" | "claude" | "codex" | "agy" | "pi")
    }
}

/// Resolves `(executor, provider/model)` into a concrete runtime driver and model ID.
pub(crate) fn resolve(executor: &str, model: &str) -> Result<(ExecutorKind, String)> {
    let (prefix, id) = model.split_once('/').context("缺少模型提供方")?;
    ensure!(
        !id.is_empty() && !id.contains(['/', ':']) && !id.chars().any(char::is_whitespace),
        "模型 ID 无效"
    );
    if prefix == "local" {
        ensure!(
            matches!(executor, "pi" | "auto"),
            "离线 local 模型仅支持 pi 或 auto 执行器"
        );
        return Ok((ExecutorKind::Pi, id.to_owned()));
    }
    let provider = super::provider(prefix)?;
    let kind = match executor {
        "auto" => match provider {
            Provider::Claude => ExecutorKind::Claude,
            Provider::Gpt => ExecutorKind::Codex,
            Provider::Gemini => ExecutorKind::Agy,
        },
        "claude" => {
            ensure!(
                provider == Provider::Claude,
                "claude 执行器只支持 anthropic/claude 模型"
            );
            ExecutorKind::Claude
        }
        "codex" => {
            ensure!(
                provider == Provider::Gpt,
                "codex 执行器只支持 openai-codex/gpt 模型"
            );
            ExecutorKind::Codex
        }
        "agy" => {
            ensure!(
                provider == Provider::Gemini,
                "agy 执行器只支持 google/gemini 模型"
            );
            ExecutorKind::Agy
        }
        "pi" => ExecutorKind::Pi,
        _ => bail!("不支持执行器 {executor}"),
    };
    if provider == Provider::Gemini {
        gemini::validate(id)?;
    }
    Ok((kind, id.to_owned()))
}

#[derive(Default, Clone, Debug, Serialize)]
pub(crate) struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// At API list prices when reported by the CLI. Subscriptions are not billed this amount.
    pub cost: f64,
}

impl Usage {
    pub(crate) fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost += other.cost;
    }
}

pub(crate) struct Request<'a> {
    pub model: &'a str,
    pub effort: &'a str,
    pub writes: bool,
    /// Declared commands by name, fully expanded. Run only through node-tools.
    pub commands: &'a BTreeMap<&'a str, Vec<String>>,
    /// Files inside the product the agent's own tools must not read.
    pub protected: &'a [tools::Protected],
    pub schema: &'a Value,
    pub product: &'a Path,
    pub dir: &'a Path,
    pub system: &'a str,
    pub prompt: &'a str,
    pub env: &'a BTreeMap<String, String>,
    pub readable: &'a [PathBuf],
    pub allow_extra_usage: bool,
    pub limit: Limit,
    pub emit: &'a dyn Fn(&str, Value) -> Result<()>,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub structured: Option<Value>,
    pub usage: Usage,
    pub extra_usage: bool,
    /// Tool calls the CLI itself refused.
    pub denied: Vec<String>,
}

/// Writes this step's node-tools configuration and returns its path.
pub(crate) fn node_tools(req: &Request<'_>, read: bool) -> Result<PathBuf> {
    let config = tools::Config {
        product: req.product.to_path_buf(),
        commands: req
            .commands
            .iter()
            .map(|(name, argv)| ((*name).to_owned(), argv.clone()))
            .collect(),
        env: req.env.clone(),
        logs: req.dir.join("commands"),
        denied: req.dir.join(DENIED),
        read,
        readable: req.readable.to_vec(),
        protected: req.protected.to_vec(),
    };
    let path = req.dir.join("node-tools.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
    Ok(path)
}

const DENIED: &str = "denied.jsonl";

/// Refusals node-tools recorded during the step.
pub(crate) fn tool_denials(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join(DENIED))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .collect()
}

/// Names of the variables a CLI should pass on to node-tools, whose commands
/// need the user's normal environment. Billing keys are never forwarded.
pub(crate) fn forwarded_env() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| !BILLING_KEYS.iter().any(|key| key.eq_ignore_ascii_case(name)))
        .collect()
}

/// Runs one stateless headless turn on the selected official CLI.
pub(crate) fn run(
    kind: ExecutorKind,
    req: &Request<'_>,
    outcome: &mut Outcome,
    activity: &mut dyn FnMut(&str),
) -> Result<()> {
    match kind {
        ExecutorKind::Claude => claude::run(req, outcome, activity),
        ExecutorKind::Codex => codex::run(req, outcome, activity),
        ExecutorKind::Agy => gemini::run(req, outcome, activity),
        ExecutorKind::Pi => bail!("Pi 执行器由 agent 模块直接调度"),
    }
}

/// Collects unique readable parent directories outside `product`.
pub(crate) fn extra_readable_dirs(product: &Path, readable: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let prod = tools::real(product);
    for path in readable {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else if let Some(parent) = path.parent() {
            parent.to_path_buf()
        } else {
            continue;
        };
        if !dir.exists() {
            continue;
        }
        let canon = tools::real(&dir);
        // Never open the product's own directory or anything above it.
        if canon.starts_with(&prod) || prod.starts_with(&canon) {
            continue;
        }
        if !dirs.contains(&canon) {
            dirs.push(canon);
        }
    }
    dirs
}

/// Parses a JSON value from either a direct structured object or a JSON text reply
/// (tolerating accidental markdown ```json fences).
pub(crate) fn parse_structured_text(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        let body = rest
            .split_once('\n')
            .map(|(_, after)| after)
            .unwrap_or(rest)
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(rest)
            .trim();
        if let Ok(v) = serde_json::from_str::<Value>(body) {
            return Ok(v);
        }
    }
    bail!("模型返回的结果不是有效的 JSON 对象")
}

/// Validates a delivered JSON value against Weft's flat object schema (`gives` or chat envelope).
pub(crate) fn validate_delivery(value: Value, schema: &Value) -> Result<Map<String, Value>> {
    let obj = value
        .as_object()
        .context("交付结果必须是 JSON 对象")?
        .clone();
    let properties = schema["properties"].as_object();
    if let Some(required) = schema["required"].as_array() {
        for key in required.iter().filter_map(Value::as_str) {
            let val = obj
                .get(key)
                .with_context(|| format!("交付缺少必填字段 {key}"))?;
            let text = val
                .as_str()
                .with_context(|| format!("交付字段 {key} 必须为字符串"))?;
            if let Some(choices) = properties
                .and_then(|p| p.get(key))
                .and_then(|prop| prop["enum"].as_array())
            {
                let allowed: Vec<&str> = choices.iter().filter_map(Value::as_str).collect();
                ensure!(
                    allowed.contains(&text),
                    "交付字段 {key} 的值“{text}”不在允许列表 [{}] 中",
                    allowed.join("、")
                );
            }
        }
    }
    if schema["additionalProperties"] == false
        && let Some(props) = properties
    {
        for key in obj.keys() {
            ensure!(props.contains_key(key), "交付包含未声明的字段 {key}");
        }
    }
    Ok(obj)
}

/// Classifies common CLI error texts into actionable Chinese diagnostics.
pub(crate) fn classify_error(provider: &str, detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("429")
        || lower.contains("rate_limit")
        || lower.contains("rate limit")
        || lower.contains("usage_limit_reached")
        || lower.contains("hit your usage limit")
        || lower.contains("spend limit")
        || lower.contains("quota")
    {
        return format!("{provider} 触发限流或额度上限（429），请稍后重试或恢复运行：{detail}");
    }
    if lower.contains("unauthorized")
        || lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("token expired")
        || lower.contains("login required")
        || lower.contains("failed to authenticate. api error: 401")
        || lower.contains("please run /login")
        || lower.contains("access token could not be refreshed")
    {
        return format!("{provider} 订阅登录已失效，请重新运行 auth login 后继续：{detail}");
    }
    format!("{provider} 执行失败：{detail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_required_fields_and_enums() {
        let schema = json!({
            "type": "object",
            "properties": {
                "verdict": {"type": "string", "enum": ["pass", "fail"]},
                "report": {"type": "string"}
            },
            "required": ["verdict", "report"],
            "additionalProperties": false
        });
        assert!(
            validate_delivery(json!({"verdict":"pass","report":"ok"}), &schema).is_ok()
        );
        assert!(
            validate_delivery(json!({"verdict":"maybe","report":"ok"}), &schema).is_err()
        );
        assert!(validate_delivery(json!({"verdict":"pass"}), &schema).is_err());
        assert!(
            validate_delivery(
                json!({"verdict":"pass","report":"ok","extra":"no"}),
                &schema
            )
            .is_err()
        );
    }

    #[test]
    fn parses_fenced_json_gracefully() -> Result<()> {
        let v = parse_structured_text("```json\n{\"ok\":\"yes\"}\n```")?;
        assert_eq!(v["ok"], "yes");
        Ok(())
    }

    #[test]
    fn classifies_rate_limit_and_auth_errors() {
        assert!(classify_error("Claude", "HTTP 429 usage_limit_reached").contains("429"));
        assert!(classify_error("Codex", "401 unauthorized token expired").contains("auth login"));
        // Texts the CLIs really printed (Claude Code 2.1.332, Codex 0.172.0).
        for text in [
            "HTTP 429  API Error: Request rejected (429) · fake limit",
            "You’ve hit your usage limit. To get more access now, send a request to your admin or try again at 4:42 PM.",
        ] {
            assert!(classify_error("Codex", text).contains("限流"), "{text}");
        }
        for text in [
            "HTTP 401  Failed to authenticate. API Error: 401 fake expired",
            "unexpected status 401 Unauthorized: fake expired, url: http://127.0.0.1:1/v1/responses",
            "Not logged in · Please run /login",
            "Your access token could not be refreshed. Please log out and sign in again.",
        ] {
            assert!(classify_error("Claude", text).contains("订阅登录已失效"), "{text}");
        }
        // Ordinary failures stay ordinary.
        for text in [
            "disk usage limit exceeded while writing the log",
            "the page could not be refreshed",
            "git: failed to authenticate with the remote",
            "see /login.html for details",
        ] {
            assert!(classify_error("Claude", text).starts_with("Claude 执行失败"), "{text}");
        }
    }
}
