//! Direct headless driver for Claude Code CLI (`claude --print --output-format stream-json`).

use super::{
    AccountSummary, AuthAdapter, AuthStatus, ModelConfig, Provider, RuntimeAdapter,
    executor::{Outcome, Request, Usage, classify_error, parse_structured_text},
};
use crate::{
    flow::{Task, TaskStatus},
    runner::{BYPASS_KEYS, Limit, Pipe, client_env, probe_combined},
    sys::{command, runtime_dir},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{fs, path::PathBuf, process::Command, time::Duration};

pub(super) struct Claude;

/// Offered when the CLI cannot be asked for the account's models.
const FALLBACK_MODELS: &[&str] = &[
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-opus-5",
    "claude-sonnet-5",
    "claude-fable-5-2",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
    "claude-haiku-4-5",
];

/// Models that answer on a subscription although the CLI does not list them yet.
const UNLISTED_MODELS: &[&str] = &["claude-opus-5-6", "claude-sonnet-5-6"];

const MODEL_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn locate() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WEFT_CLAUDE") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "WEFT_CLAUDE 需要绝对路径");
        return Ok(path);
    }
    let runtime = runtime_dir()?.join("node_modules");
    let cli_js = runtime.join("@anthropic-ai/claude-code/cli.js");
    if cli_js.is_file() {
        return Ok(cli_js);
    }
    #[cfg(windows)]
    {
        // Prefer the native binary: Rust refuses to pass multi-line arguments
        // such as the system prompt to a `.cmd` wrapper.
        for native in ["claude-code-win32-x64", "claude-code-win32-arm64"] {
            let exe = runtime.join("@anthropic-ai").join(native).join("claude.exe");
            if exe.is_file() {
                return Ok(exe);
            }
        }
        let bin = runtime.join(".bin/claude.cmd");
        if bin.is_file() {
            return Ok(bin);
        }
    }
    #[cfg(not(windows))]
    {
        let bin = runtime.join(".bin/claude");
        if bin.is_file() {
            return Ok(bin);
        }
    }
    Ok("claude".into())
}

fn claude_cmd(env: &std::collections::BTreeMap<String, String>) -> Result<Command> {
    let path = locate()?;
    let mut cmd = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mjs") || e.eq_ignore_ascii_case("js"))
    {
        let mut c = command("node");
        c.arg(path);
        c
    } else {
        command(path)
    };
    client_env(&mut cmd, env);
    Ok(cmd)
}

/// The account's models as the CLI reports them when it starts up, which asks
/// no model. The CLI is ended with its process tree if it outlives the answer.
fn reported_models() -> Result<Vec<String>> {
    let mut cmd = claude_cmd(&Default::default())?;
    cmd.args([
        "--print",
        "--restricted",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let request = json!({"type":"control_request","request_id":"models",
        "request":{"subtype":"initialize"}});
    let limit = Limit {
        cancel: Default::default(),
        timeout: MODEL_QUERY_TIMEOUT,
    };
    let pipe = Pipe::open_headless(
        cmd,
        &std::env::temp_dir(),
        Some(format!("{request}\n")),
        limit,
    )?;
    while let Some(line) = pipe.next_line()? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let response = &event["response"];
        if event["type"] == "control_response" && response["request_id"] == "models" {
            let ids: Vec<String> = response["response"]["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["resolvedModel"].as_str())
                .map(str::to_owned)
                .collect();
            ensure!(!ids.is_empty(), "Claude Code 没有报告模型");
            return Ok(ids);
        }
    }
    bail!("Claude Code 没有回答模型查询")
}

/// Newest version first, and Opus, Sonnet, Haiku, Fable within one. A release
/// date at the end of an ID is no part of its version.
fn model_order(id: &str) -> (std::cmp::Reverse<(u32, u32)>, usize) {
    let mut parts = id.strip_prefix("claude-").unwrap_or_default().split('-');
    let family = parts.next().unwrap_or_default();
    let mut number = || {
        parts
            .next()
            .filter(|part| part.len() <= 2)
            .and_then(|part| part.parse().ok())
            .unwrap_or(0)
    };
    let version = (number(), number());
    let rank = ["opus", "sonnet", "haiku", "fable"]
        .iter()
        .position(|name| *name == family)
        .unwrap_or(usize::MAX);
    (std::cmp::Reverse(version), rank)
}

impl AuthAdapter for Claude {
    fn status(&self) -> Result<AuthStatus> {
        let mut cmd = claude_cmd(&Default::default())?;
        cmd.current_dir(std::env::temp_dir())
            .args(["auth", "status"]);
        let (exit, stdout, stderr) = probe_combined(&mut cmd)?;
        let raw = if stdout.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        if let Ok(info) = serde_json::from_str::<Value>(raw) {
            if info["loggedIn"] != true {
                return Ok(AuthStatus::NotLoggedIn);
            }
            let method = info["authMethod"].as_str().unwrap_or_default();
            let api_provider = info["apiProvider"].as_str().unwrap_or_default();
            ensure!(
                method == "claude.ai" && (api_provider.is_empty() || api_provider == "firstParty"),
                "Claude 当前认证方式为 {method}（非 claude.ai 订阅 OAuth），已拒绝使用"
            );
            return Ok(AuthStatus::Ready(AccountSummary {
                mode: Provider::Claude.mode(),
                runtime: "Claude Code",
            }));
        }
        if !exit.success() {
            return Ok(AuthStatus::NotLoggedIn);
        }
        bail!("无法解析 Claude Code 认证状态：{raw}")
    }

    fn login(&self) -> Result<Command> {
        let mut cmd = claude_cmd(&Default::default())?;
        cmd.args(["auth", "login"]);
        Ok(cmd)
    }

    fn login_revision(&self) -> Option<std::time::SystemTime> {
        let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
        [
            home.join(".claude/.credentials.json"),
            home.join(".claude.json"),
        ]
        .into_iter()
        .filter_map(|p| fs::metadata(p).ok()?.modified().ok())
        .max()
    }
}

impl RuntimeAdapter for Claude {
    fn models(&self) -> Result<Vec<String>> {
        let mut ids = reported_models()
            .unwrap_or_else(|_| FALLBACK_MODELS.iter().map(|id| (*id).to_owned()).collect());
        ids.extend(UNLISTED_MODELS.iter().map(|id| (*id).to_owned()));
        ids.sort_by_cached_key(|id| (model_order(id), id.clone()));
        ids.dedup();
        Ok(ids)
    }

    fn configure(&self, model: &str) -> Result<ModelConfig> {
        Ok(ModelConfig {
            provider: "anthropic",
            model: model.into(),
            client: None,
        })
    }

    fn version_output(&self) -> Result<String> {
        let mut cmd = claude_cmd(&Default::default())?;
        cmd.current_dir(std::env::temp_dir()).arg("--version");
        Ok(probe_combined(&mut cmd)?.1)
    }
}

/// Settings passed on the command line, which win over the user's and the
/// product's. Their `env` may not move the CLI off the subscription login, and
/// an MCP call gets the node's whole time instead of minutes. A terminal command
/// that outlasts the default goes on in the background and the agent takes over
/// again; it may ask for up to the node's whole time.
fn session_settings(limit: &Limit) -> Value {
    let mut env: Map<String, Value> = BYPASS_KEYS
        .iter()
        .filter(|key| {
            ["ANTHROPIC_", "CLAUDE_", "AWS_BEARER_TOKEN_BEDROCK"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
        })
        .map(|key| ((*key).to_owned(), json!("")))
        .collect();
    for (key, time) in [
        ("BASH_DEFAULT_TIMEOUT_MS", limit.command_wait()),
        ("BASH_MAX_TIMEOUT_MS", limit.timeout),
        ("MCP_TOOL_TIMEOUT", limit.timeout),
    ] {
        env.insert(key.into(), json!(time.as_millis().to_string()));
    }
    json!({"apiKeyHelper": "", "env": env})
}

fn is_overage(info: &Value) -> bool {
    // `overageInUse` mirrors the header the Pi path checks.
    if info["isUsingOverage"] == true || info["overageInUse"] == true {
        return true;
    }
    let status = info["status"].as_str().unwrap_or_default();
    let overage_status = info["overageStatus"].as_str().unwrap_or_default();
    status == "rejected" && overage_status.starts_with("allowed")
}

/// Passes on the whole list `TodoWrite` was given.
fn emit_tasks(req: &Request<'_>, todos: &Value) -> Result<()> {
    let tasks: Vec<_> = todos
        .as_array()
        .into_iter()
        .flatten()
        .map(|todo| Task {
            text: todo["content"].as_str().unwrap_or_default().to_owned(),
            status: match todo["status"].as_str() {
                Some("completed") => TaskStatus::Done,
                Some("in_progress") => TaskStatus::Doing,
                _ => TaskStatus::Todo,
            },
        })
        .collect();
    (req.emit)(crate::flow::TASKS, crate::flow::tasks_event(&tasks))
}

pub(crate) fn run(
    req: &Request<'_>,
    outcome: &mut Outcome,
    activity: &mut dyn FnMut(&str),
) -> Result<()> {
    let schema_json = serde_json::to_string(req.schema)?;
    let mut cmd = claude_cmd(req.env)?;
    // Never pass `--bare`: Claude Code disables OAuth under `--bare`.
    // CLAUDE.md files and auto memory stay off so a step sees only what it is
    // given; the agent can still read them itself.
    cmd.env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        // Without a terminal the CLI offers no task list unless asked, and
        // `TodoWrite` says the whole list at once.
        .env("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")
        .env("CLAUDE_CODE_ENABLE_TASKS", "0");
    let settings = req.dir.join("claude-settings.json");
    fs::write(&settings, session_settings(&req.limit).to_string())?;
    cmd.args([
        "--print",
        "--dangerously-skip-permissions",
        // Nobody is there to answer a question.
        "--permission-prompts",
        "none",
        "--no-session-persistence",
        "--model",
        req.model,
        "--system-prompt",
        req.system,
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--json-schema",
        &schema_json,
    ]);
    cmd.arg("--settings").arg(&settings);
    if req.effort != "off" {
        cmd.args(["--effort", req.effort]);
    }

    let mut pipe = Pipe::open_headless(
        cmd,
        req.product,
        Some(req.prompt.to_owned()),
        req.limit.clone(),
    )?;

    let mut structured = None;
    let mut result_text = None;
    let mut api_error: Option<String> = None;

    while let Some(line) = pipe.next_line()? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                if let Some(src) = event["apiKeySource"].as_str() {
                    ensure!(
                        src == "none" || src.is_empty(),
                        "检测到 Claude Code 使用了非订阅凭据 ({src})，已中止执行"
                    );
                }
            }
            Some("rate_limit_event") => {
                let info = &event["rate_limit_info"];
                if !req.allow_extra_usage && is_overage(info) {
                    outcome.extra_usage = true;
                    bail!("开始使用额外用量，已中止这一步");
                }
            }
            Some("stream_event") => {
                let delta = &event["event"]["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(text) = delta["text"].as_str().filter(|s| !s.is_empty()) {
                            (req.emit)("text_delta", json!({"delta": text}))?;
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) = delta["thinking"].as_str().filter(|s| !s.is_empty()) {
                            (req.emit)("thinking_delta", json!({"delta": text}))?;
                        }
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                if let Some(blocks) = event["message"]["content"].as_array() {
                    for block in blocks {
                        if block["type"] == "tool_use" {
                            let name = block["name"].as_str().unwrap_or_default();
                            let input = &block["input"];
                            // The step's own list, not one a subagent keeps.
                            if name == "TodoWrite" {
                                if event["parent_tool_use_id"].is_null() {
                                    emit_tasks(req, &input["todos"])?;
                                }
                                continue;
                            }
                            // Fetching that tool is not work on the step either.
                            if name == "ToolSearch" && input["query"] == "select:TodoWrite" {
                                continue;
                            }
                            activity(&crate::flow::call_label(name, input, req.product));
                            (req.emit)(
                                "tool_start",
                                json!({
                                    "toolCallId": block["id"],
                                    "toolName": name,
                                    "args": input,
                                }),
                            )?;
                        }
                    }
                }
            }
            Some("user") => {
                if let Some(blocks) = event["message"]["content"].as_array() {
                    for block in blocks {
                        if block["type"] == "tool_result" {
                            (req.emit)(
                                "tool_end",
                                json!({
                                    "toolCallId": block["tool_use_id"],
                                    "toolName": "tool",
                                    "isError": block["is_error"] == true,
                                    "result": {"content": block["content"]},
                                }),
                            )?;
                        }
                    }
                }
            }
            Some("result") => {
                let u = &event["usage"];
                let step_usage = Usage {
                    input: u["input_tokens"].as_u64().unwrap_or(0),
                    output: u["output_tokens"].as_u64().unwrap_or(0),
                    cache_read: u["cache_read_input_tokens"].as_u64().unwrap_or(0),
                    cache_write: u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                    cost: event["total_cost_usd"].as_f64().unwrap_or(0.0),
                };
                outcome.usage.add(&step_usage);
                for denial in event["permission_denials"].as_array().into_iter().flatten() {
                    let input = &denial["tool_input"];
                    let target = ["file_path", "path", "pattern", "command"]
                        .iter()
                        .find_map(|k| input[*k].as_str())
                        .unwrap_or_default();
                    let tool = denial["tool_name"].as_str().unwrap_or("tool");
                    outcome
                        .denied
                        .push(format!("{tool} 被拒 {target}").trim_end().to_owned());
                }
                let err_msg = (event["is_error"] == true).then(|| {
                    let status = event["api_error_status"]
                        .as_u64()
                        .map(|code| format!("HTTP {code} "))
                        .unwrap_or_default();
                    let kind = event["api_error"].as_str().unwrap_or_default();
                    let msg = event["result"].as_str().unwrap_or("Claude Code 执行出错");
                    format!("{status}{kind} {msg}").trim().to_owned()
                });
                (req.emit)(
                    "message_end",
                    json!({
                        "stopReason": event["stop_reason"],
                        "error": err_msg,
                        "usage": step_usage,
                    }),
                )?;
                if let Some(err) = err_msg {
                    api_error = Some(err);
                } else {
                    if !event["structured_output"].is_null() {
                        structured = Some(event["structured_output"].clone());
                    }
                    if let Some(text) = event["result"].as_str() {
                        result_text = Some(text.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    let status = pipe.wait_status()?;
    if let Some(err) = api_error {
        bail!("{}", classify_error("Claude", &err));
    }
    if !status.success() {
        let stderr = pipe.stderr_summary();
        let detail = if stderr.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            stderr
        };
        bail!("{}", classify_error("Claude", &detail));
    }
    outcome.structured = match structured {
        Some(v) => Some(v),
        None => match result_text {
            Some(text) if !text.trim().is_empty() => {
                Some(parse_structured_text(&text).context("Claude 未返回符合 Schema 的 JSON 交付")?)
            }
            _ => None,
        },
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overage_is_read_from_real_rate_limit_events() {
        // As printed by Claude Code 2.1.332 on a subscription within its limits.
        let allowed = json!({"status":"allowed","rateLimitType":"five_hour","overageStatus":"rejected",
            "overageDisabledReason":"org_level_disabled_until","isUsingOverage":false});
        assert!(!is_overage(&allowed));
        for (key, value) in [("isUsingOverage", json!(true)), ("overageInUse", json!(true))] {
            let mut info = allowed.clone();
            info[key] = value;
            assert!(is_overage(&info), "{info}");
        }
        assert!(is_overage(&json!({"status":"rejected","overageStatus":"allowed_warning"})));
        assert!(!is_overage(&json!({"status":"rejected","overageStatus":"rejected"})));
    }
}
