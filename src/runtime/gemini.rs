//! Antigravity CLI auth and direct headless stream-json driver for Google OAuth.

use super::{
    AccountSummary, AuthAdapter, AuthStatus, ModelConfig, Provider, RuntimeAdapter, effort,
    executor::{Outcome, Request, Usage, classify_error, parse_structured_text},
};
use crate::{
    runner::{Pipe, client_env, probe},
    sys::{command, data_dir},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

pub(super) struct Gemini;

fn client() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WEFT_AGY") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "WEFT_AGY 需要绝对路径");
        return Ok(path);
    }
    #[cfg(windows)]
    {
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
    }
    #[cfg(not(windows))]
    {
        let runtime = data_dir()?.join("runtime/antigravity/antigravity");
        if runtime.is_file() {
            return Ok(runtime);
        }
    }
    Ok("agy".into())
}

fn agy_with_env(env: &std::collections::BTreeMap<String, String>) -> Result<Command> {
    let path = client()?;
    let mut cmd = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mjs") || e.eq_ignore_ascii_case("js"))
    {
        let mut cmd = command("node");
        cmd.arg(path);
        cmd
    } else {
        command(path)
    };
    client_env(&mut cmd, env);
    Ok(cmd)
}

fn agy() -> Result<Command> {
    let mut cmd = agy_with_env(&Default::default())?;
    cmd.current_dir(std::env::temp_dir());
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
        // `agy` lists a family once per level; the level is picked separately.
        let mut ids: Vec<String> = Vec::new();
        for id in text
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|id| validate(id).is_ok())
            .map(effort::gemini_family)
        {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_owned());
            }
        }
        Ok(ids)
    }

    fn configure(&self, model: &str) -> Result<ModelConfig> {
        validate(model)?;
        Ok(ModelConfig {
            provider: "weft-gemini",
            model: model.into(),
            client: Some(client()?),
        })
    }

    fn version_output(&self) -> Result<String> {
        Ok(probe(agy()?.arg("--version"))?.1)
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

struct ConversationGuard(Option<String>);
impl Drop for ConversationGuard {
    fn drop(&mut self) {
        if let Some(id) = self.0.take()
            && let Ok(mut cmd) = agy()
        {
            cmd.args(["conversations", "clean", "--yes", &id]);
            let _ = probe(&mut cmd);
        }
    }
}

pub(crate) fn run(
    req: &Request<'_>,
    outcome: &mut Outcome,
    activity: &mut dyn FnMut(&str),
) -> Result<()> {
    validate(req.model)?;
    let schema_json = serde_json::to_string(req.schema)?;
    let schema_arg = if schema_json.len() <= 4096 {
        schema_json
    } else {
        let schema_file = req.dir.join("agy-schema.json");
        fs::write(&schema_file, serde_json::to_vec_pretty(req.schema)?)?;
        schema_file.to_string_lossy().into_owned()
    };

    // Antigravity cannot confine writes or commands to a node's declared
    // scope, so `agent::run` only sends it read-only nodes without commands.
    let deny = [
        "read_url(*)",
        "execute_url(*)",
        "mcp(*)",
        "write_file(*)",
        "command(*)",
    ];
    let settings = json!({
        "useG1Credits": false,
        "allowNonWorkspaceAccess": false,
        "permissions": { "deny": deny },
    });

    let mut cmd = agy_with_env(req.env)?;
    cmd.args([
        "--model",
        req.model,
        "--sandbox",
        "--no-server",
        "--disable-slash-commands",
        "--settings",
        &settings.to_string(),
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--json-schema",
        &schema_arg,
    ]);
    if req.effort != "off" {
        cmd.args(["--effort", req.effort]);
    }

    let content = format!("{}\n\n{}", req.system, req.prompt);
    let payload = format!(
        "{}\n",
        json!({"event": "user", "message": {"content": content}})
    );

    let mut pipe = Pipe::open_headless(cmd, req.product, Some(payload), req.limit.clone())?;
    let mut conv_guard = ConversationGuard(None);
    let mut structured = None;
    let mut response_text = None;
    let mut failure: Option<String> = None;

    while let Some(line) = pipe.next_line()? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match event["event"].as_str() {
            Some("init") => {
                if let Some(id) = event["conversation_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                {
                    conv_guard.0 = Some(id.to_owned());
                }
            }
            Some("step_update") => {
                let u = &event["step_update"];
                if conv_guard.0.is_none()
                    && let Some(id) = u["conversation_id"].as_str().filter(|s| !s.is_empty())
                {
                    conv_guard.0 = Some(id.to_owned());
                }
                let step_idx = u["step_index"].as_u64().unwrap_or(0);
                match u["step_type"].as_str() {
                    Some("tool") => {
                        let name = u["tool_name"].as_str().unwrap_or("tool");
                        let info = &u["tool_info"];
                        let state = u["state"].as_str().unwrap_or_default();
                        if state == "ACTIVE" {
                            let detail = ["Path", "path", "Query", "CommandLine"]
                                .iter()
                                .find_map(|k| info["parameters"][*k].as_str())
                                .unwrap_or_default();
                            activity(format!("{name} {detail}").trim_end());
                            (req.emit)(
                                "tool_start",
                                json!({
                                    "toolCallId": format!("agy-{step_idx}"),
                                    "toolName": name,
                                    "args": info["parameters"],
                                }),
                            )?;
                        } else if state == "DONE" {
                            (req.emit)(
                                "tool_end",
                                json!({
                                    "toolCallId": format!("agy-{step_idx}"),
                                    "toolName": name,
                                    "isError": false,
                                    "result": {"content": [{"type": "text", "text": info["output"].as_str().unwrap_or_default()}]},
                                }),
                            )?;
                        }
                    }
                    Some("agent_response") => {
                        if let Some(delta) = u["thinking_delta"].as_str().filter(|s| !s.is_empty())
                        {
                            (req.emit)("thinking_delta", json!({"delta": delta}))?;
                        }
                        if let Some(delta) = u["text_delta"].as_str().filter(|s| !s.is_empty()) {
                            (req.emit)("text_delta", json!({"delta": delta}))?;
                        }
                    }
                    _ => {}
                }
            }
            Some("result") => {
                let res = &event["result"];
                if conv_guard.0.is_none()
                    && let Some(id) = res["conversation_id"].as_str().filter(|s| !s.is_empty())
                {
                    conv_guard.0 = Some(id.to_owned());
                }
                let u = &res["usage"];
                let step_usage = Usage {
                    input: u["input_tokens"].as_u64().unwrap_or(0),
                    output: u["output_tokens"].as_u64().unwrap_or(0),
                    cache_read: u["cache_read_tokens"].as_u64().unwrap_or(0),
                    cache_write: 0,
                    cost: 0.0,
                };
                outcome.usage.add(&step_usage);
                let ok = res["status"] == "SUCCESS";
                let err_msg = (!ok).then(|| {
                    res["error"]
                        .as_str()
                        .or_else(|| res["response"].as_str())
                        .unwrap_or("Antigravity 未完成请求")
                        .to_owned()
                });
                (req.emit)(
                    "message_end",
                    json!({
                        "stopReason": res["status"],
                        "error": err_msg,
                        "usage": step_usage,
                    }),
                )?;
                if let Some(err) = err_msg {
                    failure = Some(err);
                } else {
                    if !res["structured_output"].is_null() {
                        structured = Some(res["structured_output"].clone());
                    }
                    if let Some(text) = res["response"].as_str() {
                        response_text = Some(text.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    let status = pipe.wait_status()?;
    if let Some(err) = failure {
        bail!("{}", classify_error("Gemini", &err));
    }
    if !status.success() {
        let stderr = pipe.stderr_summary();
        let detail = if stderr.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            stderr
        };
        bail!("{}", classify_error("Gemini", &detail));
    }
    outcome.structured = match structured {
        Some(v) => Some(v),
        None => match response_text {
            Some(text) if !text.trim().is_empty() => {
                Some(parse_structured_text(&text).context("Gemini 未返回符合 Schema 的 JSON 交付")?)
            }
            _ => None,
        },
    };
    Ok(())
}
