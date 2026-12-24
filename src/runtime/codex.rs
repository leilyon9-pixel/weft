//! Direct headless driver for OpenAI Codex CLI (`codex exec --json`).

use super::{
    AccountSummary, AuthAdapter, AuthStatus, ModelConfig, Provider, RuntimeAdapter,
    executor::{Outcome, Request, SESSION, Session, Usage, classify_error, parse_structured_text},
    service_tier,
};
use crate::{
    flow::{Task, TaskStatus},
    runner::{Pipe, client_env, probe_combined},
    sys::{command, runtime_dir},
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
    let runtime = runtime_dir()?.join("node_modules/@openai");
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
    client_env(&mut cmd, env);
    Ok(cmd)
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

/// Keeps the session on the ChatGPT subscription whatever provider or endpoint
/// the user's config names; the rest of that config applies.
const SUBSCRIPTION_CONFIG: [&str; 4] = [
    r#"model_provider="openai""#,
    r#"forced_login_method="chatgpt""#,
    r#"openai_base_url="https://chatgpt.com/backend-api/codex""#,
    r#"chatgpt_base_url="https://chatgpt.com/backend-api/""#,
];

/// Codex only says what is done, so while the turn goes on the first of the
/// rest is taken to be what it is on.
fn todo_tasks(items: &Value, ended: bool) -> Vec<Task> {
    let mut doing = !ended;
    items
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| Task {
            text: item["text"].as_str().unwrap_or_default().to_owned(),
            status: if item["completed"] == true {
                TaskStatus::Done
            } else if std::mem::take(&mut doing) {
                TaskStatus::Doing
            } else {
                TaskStatus::Todo
            },
        })
        .collect()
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
    // `resume` takes the directory only in front of it.
    cmd.args(["exec", "-C"]).arg(req.product);
    match req.session {
        Session::Once => {
            cmd.arg("--ephemeral");
        }
        Session::Kept => {}
        Session::Resumed(_) => {
            cmd.arg("resume");
        }
    }
    cmd.args([
        // Trial copies are plain directories, not Git repositories.
        "--skip-git-repo-check",
        "--dangerously-bypass-approvals-and-sandbox",
        // AGENTS.md and memories stay out so a step sees only what it is given;
        // the agent can still read the files itself.
        "-c",
        "project_doc_max_bytes=0",
        "-c",
        "memories.use_memories=false",
        // Not on by default here; the step's task list comes from it.
        "-c",
        "tools.update_plan.enabled=true",
    ]);
    for setting in SUBSCRIPTION_CONFIG {
        cmd.args(["-c", setting]);
    }
    if req.effort != "off" {
        cmd.args(["-c", &format!("model_reasoning_effort=\"{}\"", req.effort)]);
    }
    match req.service_tier {
        // Codex sends no tier for `default`, whatever the config or the model
        // catalog would pick.
        service_tier::STANDARD => {
            cmd.args(["-c", r#"service_tier="default""#]);
        }
        // With the feature off in the user's config the tier is dropped silently.
        service_tier::FAST => {
            cmd.args(["-c", r#"service_tier="priority""#, "-c", "features.fast_mode=true"]);
        }
        _ => {}
    }
    cmd.args(["-m", req.model, "--json", "--output-schema"])
        .arg(&schema_file)
        .arg("-o")
        .arg(&out_file);
    let stdin_prompt = match req.session {
        // The session began with the system text.
        Session::Resumed(id) => {
            cmd.arg(id);
            req.prompt.to_owned()
        }
        _ => format!("{}\n\n{}", req.system, req.prompt),
    };
    cmd.arg("-");
    let mut pipe = Pipe::open_headless(cmd, req.product, Some(stdin_prompt), req.limit.clone())?;

    let mut last_message: Option<String> = None;
    let mut turn_error: Option<String> = None;

    while let Some(line) = pipe.next_line()? {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // The task list is reported whole each time it changes.
        if event["item"]["type"] == "todo_list" {
            let ended = event["type"] == "item.completed";
            let tasks = todo_tasks(&event["item"]["items"], ended);
            (req.emit)(crate::flow::TASKS, crate::flow::tasks_event(&tasks))?;
            continue;
        }
        match event["type"].as_str() {
            Some("thread.started") => {
                if let (Session::Kept, Some(id)) = (req.session, event["thread_id"].as_str()) {
                    (req.emit)(SESSION, json!({"id": id}))?;
                }
            }
            Some("item.started") => {
                let item = &event["item"];
                let id = item["id"].as_str().unwrap_or_default();
                match item["type"].as_str() {
                    Some("command_execution") => {
                        let args = json!({"command": item["command"].as_str().unwrap_or_default()});
                        activity(&crate::flow::call_label(
                            "command_execution",
                            &args,
                            req.product,
                        ));
                        (req.emit)(
                            "tool_start",
                            json!({
                                "toolCallId": id,
                                "toolName": "command_execution",
                                "args": args,
                            }),
                        )?;
                    }
                    Some("mcp_tool_call") => {
                        let tool = item["tool"].as_str().unwrap_or("mcp");
                        activity(&crate::flow::call_label(tool, &item["arguments"], req.product));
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
                    Some("web_search") => {
                        let args = json!({"query": item["query"].as_str().unwrap_or_default()});
                        activity(&crate::flow::call_label("web_search", &args, req.product));
                        (req.emit)(
                            "tool_start",
                            json!({
                                "toolCallId": id,
                                "toolName": "web_search",
                                "args": args,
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
                    Some("error")
                        if req.service_tier == service_tier::FAST
                            && item["message"].as_str().is_some_and(|m| {
                                m.contains("service tier") && m.contains("will be omitted")
                            }) =>
                    {
                        let notice = service_tier::FAST_UNAVAILABLE;
                        outcome.notice = Some(notice);
                        activity(notice);
                        (req.emit)("notice", json!({"message": notice}))?;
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
    if let Some(err) = turn_error {
        bail!("{}", classify_error(crate::auth::Provider::Gpt.name(), &err));
    }
    if !status.success() {
        let stderr = pipe.stderr_summary();
        let detail = if stderr.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            stderr
        };
        bail!("{}", classify_error(crate::auth::Provider::Gpt.name(), &detail));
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
