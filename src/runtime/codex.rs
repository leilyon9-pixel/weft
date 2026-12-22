//! Direct headless driver for OpenAI Codex CLI (`codex exec --ephemeral --json`).

use super::{
    AccountSummary, AuthAdapter, AuthStatus, ModelConfig, Provider, RuntimeAdapter,
    executor::{
        Outcome, Request, Usage, classify_error, forwarded_env, node_tools,
        parse_structured_text,
    },
};
use crate::{
    runner::{Pipe, probe, probe_combined, subscription_env},
    sys::{cli_exe, command, data_dir},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

pub(super) struct Codex;

const DEFAULT_CODEX_MODELS: &[&str] = &["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-sol"];

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".codex")))
}

pub(super) fn locate() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WEFT_CODEX") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "WEFT_CODEX 需要绝对路径");
        return Ok(path);
    }
    let runtime = data_dir()?.join("runtime/node_modules/@openai");
    #[cfg(windows)]
    {
        let native =
            runtime.join("codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
        if native.is_file() {
            return Ok(native);
        }
        let native_arm =
            runtime.join("codex-win32-arm64/vendor/aarch64-pc-windows-msvc/bin/codex.exe");
        if native_arm.is_file() {
            return Ok(native_arm);
        }
    }
    let js = runtime.join("codex/bin/codex.js");
    if js.is_file() {
        return Ok(js);
    }
    Ok("codex".into())
}

fn codex_cmd(env: &std::collections::BTreeMap<String, String>) -> Result<Command> {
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
    cmd.envs(env);
    subscription_env(&mut cmd);
    Ok(cmd)
}

#[cfg(windows)]
fn windows_sandbox_mode() -> &'static str {
    let Some(home) = codex_home() else {
        return "elevated";
    };
    let Ok(text) = fs::read_to_string(home.join("config.toml")) else {
        return "unelevated";
    };
    let mut in_windows = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            in_windows = line == "[windows]";
            continue;
        }
        if in_windows
            && let Some((key, val)) = line.split_once('=')
            && key.trim() == "sandbox"
        {
            let clean = val.trim().trim_matches('"').trim_matches('\'');
            if clean == "elevated" {
                return "elevated";
            }
            if clean == "unelevated" {
                return "unelevated";
            }
        }
    }
    // Check dotted `windows.sandbox = "elevated"` form too.
    if text.contains("windows.sandbox") && text.contains("elevated") {
        return "elevated";
    }
    "unelevated"
}

impl AuthAdapter for Codex {
    fn status(&self) -> Result<AuthStatus> {
        let mut cmd = codex_cmd(&Default::default())?;
        cmd.current_dir(std::env::temp_dir())
            .args(["login", "status"]);
        let (exit, stdout, stderr) = probe_combined(&mut cmd)?;
        let combined = format!("{stdout}\n{stderr}");
        if exit.success() && combined.contains("ChatGPT") {
            return Ok(AuthStatus::Ready(AccountSummary {
                mode: Provider::Gpt.mode(),
                runtime: "Codex CLI",
            }));
        }
        if combined.to_ascii_lowercase().contains("api key") {
            bail!("Codex 当前使用 API Key 登录，请切换为 ChatGPT OAuth 订阅登录");
        }
        if !exit.success() || combined.to_ascii_lowercase().contains("not logged in") {
            return Ok(AuthStatus::NotLoggedIn);
        }
        Ok(AuthStatus::NotLoggedIn)
    }

    fn login(&self) -> Result<Command> {
        let mut cmd = codex_cmd(&Default::default())?;
        cmd.arg("login");
        Ok(cmd)
    }

    fn login_revision(&self) -> Option<std::time::SystemTime> {
        fs::metadata(codex_home()?.join("auth.json"))
            .ok()?
            .modified()
            .ok()
    }
}

/// Reads visible model slugs from Codex's local catalog cache. Never reads
/// credentials, endpoints or instructions.
pub(crate) fn cached_models() -> Vec<String> {
    let Some(home) = codex_home() else {
        return Vec::new();
    };
    ["models_cache.json", "models_cache.codex_work_desktop.json"]
        .iter()
        .filter_map(|name| fs::read(home.join(name)).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .flat_map(|catalog| {
            catalog["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["visibility"] == "list")
                .filter_map(|row| row["slug"].as_str())
                .filter(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                })
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

impl RuntimeAdapter for Codex {
    fn models(&self) -> Result<Vec<String>> {
        let mut ids = cached_models();
        ids.extend(DEFAULT_CODEX_MODELS.iter().map(|id| (*id).to_owned()));
        Ok(ids)
    }

    fn configure(&self, model: &str) -> Result<ModelConfig> {
        Ok(ModelConfig {
            provider: "openai-codex",
            model: model.into(),
            client: None,
        })
    }

    fn version_output(&self) -> Result<String> {
        let mut cmd = codex_cmd(&Default::default())?;
        cmd.current_dir(std::env::temp_dir()).arg("--version");
        Ok(probe_combined(&mut cmd)?.1)
    }
}

/// Built-in Codex tools a node never gets (checked against `codex features list`).
/// Sub-agents would run outside node-tools, so every way to spawn or talk to
/// one is off too.
const DISABLED_FEATURES: [&str; 14] = [
    "shell_tool",
    "apps",
    "plugins",
    "goals",
    "image_generation",
    "tool_suggest",
    "browser_use",
    "computer_use",
    "multi_agent",
    "multi_agent_v2",
    "multi_agent_v2_dynamic_tools",
    "runtime_agent_instances",
    "agent_message_board",
    "agent_message_board_mcp",
];

/// Codex gives some models sub-agent tools through the catalog's
/// `multi_agent_version`, whatever the feature flags say. Sub-agents would work
/// outside node-tools, so the node gets the catalog without that field.
fn model_catalog(req: &Request<'_>) -> Result<PathBuf> {
    let mut cmd = codex_cmd(req.env)?;
    cmd.current_dir(std::env::temp_dir()).args(["debug", "models"]);
    let (status, out) = probe(&mut cmd)?;
    ensure!(status.success(), "无法读取 Codex 模型目录，没有启动节点以免它拿到子代理工具");
    let mut catalog: Value = serde_json::from_str(&out).context("Codex 模型目录不是 JSON")?;
    for model in catalog["models"]
        .as_array_mut()
        .context("Codex 模型目录缺少 models")?
    {
        if let Some(model) = model.as_object_mut() {
            model.remove("multi_agent_version");
        }
    }
    let file = req.dir.join("codex-models.json");
    fs::write(&file, serde_json::to_vec(&catalog)?)?;
    Ok(file)
}

fn map_effort(effort: &str) -> &'static str {
    match effort {
        "off" | "minimal" => "minimal",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "max" => "xhigh",
        _ => "medium",
    }
}

pub(crate) fn run(
    req: &Request<'_>,
    outcome: &mut Outcome,
    activity: &mut dyn FnMut(&str),
) -> Result<()> {
    let schema_file = req.dir.join("codex-schema.json");
    let out_file = req.dir.join("codex-last.json");
    fs::write(&schema_file, serde_json::to_vec_pretty(req.schema)?)?;
    let _ = fs::remove_file(&out_file);

    let mut cmd = codex_cmd(req.env)?;
    cmd.args([
        "exec",
        "--ephemeral",
        // Trial copies are plain directories, not Git repositories.
        "--skip-git-repo-check",
        "--ignore-user-config",
        "--ignore-rules",
        "-c",
        "project_doc_max_bytes=0",
        "-c",
        &format!("model_reasoning_effort=\"{}\"", map_effort(req.effort)),
        "-c",
        "web_search=\"disabled\"",
    ]);
    // No shell: commands run only through node-tools, which also provides the
    // read tools. Connectors, plugins and other built-ins are outside any node's
    // declared scope.
    for feature in DISABLED_FEATURES {
        cmd.args(["--disable", feature]);
    }
    cmd.arg("-c").arg(format!(
        "model_catalog_json={}",
        json!(model_catalog(req)?)
    ));
    if req.writes {
        // The system temp directories are writable by default; keep writes in
        // the product copy.
        cmd.args([
            "-s",
            "workspace-write",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
        ]);
    } else {
        cmd.args(["-s", "read-only"]);
    }
    let config = node_tools(req, true)?;
    let toml = |value: Value| value.to_string();
    let server = |key: &str, value: String| format!("mcp_servers.weft.{key}={value}");
    for setting in [
        server("command", toml(json!(cli_exe()?))),
        server("args", toml(json!(["node-tools", config]))),
        server("env_vars", toml(json!(forwarded_env()))),
        server("default_tools_approval_mode", toml(json!("approve"))),
        server("startup_timeout_sec", "30".into()),
        server("tool_timeout_sec", req.limit.timeout.as_secs().to_string()),
    ] {
        cmd.arg("-c").arg(setting);
    }
    #[cfg(windows)]
    {
        cmd.args([
            "-c",
            &format!("windows.sandbox=\"{}\"", windows_sandbox_mode()),
        ]);
    }
    cmd.arg("-C")
        .arg(req.product)
        .args(["-m", req.model, "--json", "--output-schema"])
        .arg(&schema_file)
        .arg("-o")
        .arg(&out_file)
        .arg("-");

    let stdin_prompt = format!("{}\n\n{}", req.system, req.prompt);
    let mut pipe = Pipe::open_headless(cmd, req.product, Some(stdin_prompt), req.limit.clone())?;

    let mut last_message: Option<String> = None;
    let mut turn_error: Option<String> = None;

    while let Some(line) = pipe.next_line()? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("item.started") => {
                let item = &event["item"];
                let id = item["id"].as_str().unwrap_or_default();
                match item["type"].as_str() {
                    Some("command_execution") => {
                        let text = item["command"].as_str().unwrap_or_default();
                        activity(format!("exec {text}").trim_end());
                        (req.emit)(
                            "tool_start",
                            json!({
                                "toolCallId": id,
                                "toolName": "command_execution",
                                "args": {"command": text},
                            }),
                        )?;
                    }
                    Some("mcp_tool_call") => {
                        let tool = item["tool"].as_str().unwrap_or("mcp");
                        activity(tool);
                        (req.emit)(
                            "tool_start",
                            json!({
                                "toolCallId": id,
                                "toolName": tool,
                                "args": item["arguments"],
                            }),
                        )?;
                    }
                    _ => {}
                }
            }
            Some("item.completed") => {
                let item = &event["item"];
                let id = item["id"].as_str().unwrap_or_default();
                match item["type"].as_str() {
                    Some("reasoning") => {
                        if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                            (req.emit)("thinking_delta", json!({"delta": text}))?;
                        }
                    }
                    Some("agent_message") => {
                        if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                            (req.emit)("text_delta", json!({"delta": text}))?;
                            last_message = Some(text.to_owned());
                        }
                    }
                    Some("command_execution") => {
                        let failed = item["exit_code"].as_i64().is_some_and(|c| c != 0)
                            || item["status"] == "failed";
                        (req.emit)(
                            "tool_end",
                            json!({
                                "toolCallId": id,
                                "toolName": "command_execution",
                                "isError": failed,
                                "result": {"content": [{"type": "text", "text": item["aggregated_output"].as_str().unwrap_or_default()}]},
                            }),
                        )?;
                    }
                    Some("file_change") => {
                        (req.emit)(
                            "tool_end",
                            json!({
                                "toolCallId": id,
                                "toolName": "file_change",
                                "isError": item["status"] == "failed",
                                "result": item["changes"],
                            }),
                        )?;
                    }
                    _ => {}
                }
            }
            Some("turn.completed") => {
                let u = &event["usage"];
                let step_usage = Usage {
                    input: u["input_tokens"].as_u64().unwrap_or(0),
                    output: u["output_tokens"].as_u64().unwrap_or(0),
                    cache_read: u["cached_input_tokens"].as_u64().unwrap_or(0),
                    cache_write: u["cache_write_input_tokens"].as_u64().unwrap_or(0),
                    cost: 0.0,
                };
                outcome.usage.add(&step_usage);
                (req.emit)(
                    "message_end",
                    json!({
                        "stopReason": "end_turn",
                        "error": Value::Null,
                        "usage": step_usage,
                    }),
                )?;
            }
            Some("turn.failed") => {
                let msg = event["error"]["message"]
                    .as_str()
                    .or_else(|| event["message"].as_str())
                    .unwrap_or("Codex 执行失败");
                turn_error = Some(msg.to_owned());
            }
            Some("error") => {
                let msg = event["message"].as_str().unwrap_or("Codex 发生错误");
                turn_error = Some(msg.to_owned());
            }
            _ => {}
        }
    }

    let status = pipe.wait_status()?;
    // Codex reports patches its sandbox refused only on stderr.
    outcome.denied.extend(
        pipe.stderr_summary()
            .lines()
            .filter_map(|line| line.split_once("error=patch rejected: "))
            .map(|(_, reason)| format!("apply_patch 被拒 {reason}")),
    );
    if let Some(err) = turn_error {
        bail!("{}", classify_error("Codex", &err));
    }
    if !status.success() {
        let stderr = pipe.stderr_summary();
        let detail = if stderr.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            stderr
        };
        bail!("{}", classify_error("Codex", &detail));
    }
    let raw = fs::read_to_string(&out_file)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(last_message);
    if let Some(text) = raw {
        outcome.structured =
            Some(parse_structured_text(&text).context("Codex 未返回符合 Schema 的 JSON 交付")?);
    }
    Ok(())
}
