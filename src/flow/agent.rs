//! Dispatches agent nodes and read-only chats to the resolved executor
//! (official stateless CLIs by default, with transitional Pi 1.6.1 compatibility).

use super::{
    Input,
    definition::{Give, Kind, Node, Workflow},
};
use crate::{
    runner::{Limit, Pipe, inherited_login_dirs, packaged_with_env, pi_turn},
    runtime::{
        self, effort,
        executor::{self, ExecutorKind},
        tools,
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const EXTENSION: &str = include_str!("../../assets/weft-node.mjs");

/// What the workflow's agents need and this machine lacks.
pub(super) fn missing(workflow: &Workflow) -> Result<Vec<String>> {
    let mut pairs = BTreeSet::new();
    let mut needs_pi = false;
    let mut problems = Vec::new();
    for node in workflow.nodes.iter().filter(|n| n.kind == Kind::Agent) {
        let agent = workflow.agent(node)?;
        let Some(provider) = agent.model.split('/').next() else {
            continue;
        };
        if let Ok((ExecutorKind::Agy, _)) = executor::resolve(&agent.executor, &agent.model)
            && let Err(error) = agy_scope(node.writes, !node.commands.is_empty())
        {
            problems.push(format!("节点 {}：{error}", node.id));
        }
        if let Err(error) = effort::check(&agent.executor, &agent.model, &agent.effort) {
            problems.push(format!("节点 {}：{error}", node.id));
        }
        if agent.executor == "pi" || provider == "local" {
            needs_pi = true;
        }
        pairs.insert((agent.executor.as_str(), provider));
    }
    if pairs.is_empty() {
        return Ok(problems);
    }
    let pi_missing = needs_pi
        && match runtime::require_pi() {
            Ok(()) => false,
            Err(error) => {
                problems.push(format!("需要 Pi 1.6.1：{error}"));
                true
            }
        };
    for (exec, provider) in pairs {
        if exec == "pi" && pi_missing {
            continue;
        }
        if let Err(err) = runtime::preflight_for(exec, provider) {
            problems.push(err.to_string());
        }
    }
    Ok(problems)
}

pub(super) struct Job<'a> {
    pub emit: &'a dyn Fn(&str, Value) -> Result<()>,
    pub executor: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub writes: bool,
    /// What structured delivery takes.
    pub schema: Value,
    /// The product copy the agent works in.
    pub product: &'a Path,
    /// Where this step keeps its files.
    pub dir: &'a Path,
    pub system: &'a str,
    pub prompt: &'a str,
    /// Commands the node may run by name.
    pub commands: BTreeMap<&'a str, Vec<String>>,
    pub env: &'a BTreeMap<String, String>,
    /// Files outside the product copy that may be read.
    pub readable: Vec<PathBuf>,
    /// Pi only: block active reads into `workflows/*/nodes/*` unless explicitly
    /// allowed. Official CLIs always block other nodes' bodies.
    pub isolate_workflows: bool,
    pub allowed_files: Vec<String>,
    pub allow_extra_usage: bool,
    pub limit: Limit,
}

#[derive(Default, Serialize)]
pub(super) struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// At API list prices. A subscription is not charged this amount.
    pub cost: f64,
}

impl Usage {
    fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost += other.cost;
    }

    fn from_exec(u: &executor::Usage) -> Self {
        Self {
            input: u.input,
            output: u.output,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
            cost: u.cost,
        }
    }
}

#[derive(Default)]
pub(super) struct Report {
    pub outputs: Option<Map<String, Value>>,
    pub denied: Vec<String>,
    pub usage: Usage,
    pub extra_usage: bool,
    /// The agent changed files it may not touch; they were put back.
    pub tampered: bool,
}

impl Report {
    /// The usage figures stored for the step.
    pub fn usage_json(&self) -> Value {
        json!(self.usage)
    }
}

/// Runs the node once. `report` is filled in even when this returns an error,
/// which means the node was cut short rather than that it did poor work.
pub(super) fn run(job: &Job, report: &mut Report, activity: &mut dyn FnMut(&str)) -> Result<()> {
    effort::check(job.executor, job.model, job.effort)?;
    let (kind, model_id) = executor::resolve(job.executor, job.model)?;
    if kind == ExecutorKind::Pi {
        return run_pi(job, report, activity);
    }
    // Official CLIs have no hook into their tools, so every node is isolated
    // through permission rules (Claude) or node-tools (Codex).
    let originals = protected_files(job.product, &job.allowed_files)?
        .into_iter()
        .map(|path| Ok((fs::read(&path)?, path)))
        .collect::<Result<Vec<_>>>()?;
    let protected: Vec<_> = originals
        .iter()
        .map(|(bytes, path)| tools::Protected {
            path: path.clone(),
            digest: tools::digest(bytes),
        })
        .collect();
    if kind == ExecutorKind::Agy {
        agy_scope(job.writes, !job.commands.is_empty())?;
        ensure!(
            protected.is_empty(),
            "Antigravity 无法拦截读取其他节点正文，产品副本含工作流或角色正文时不能使用"
        );
    }
    let provider_prefix = job.model.split('/').next().unwrap_or_default();
    runtime::preflight_for(job.executor, provider_prefix)?;

    let logs = job.dir.join("commands");
    fs::create_dir_all(&logs)?;
    let mut readable = job.readable.clone();
    readable.push(logs);
    let mut outcome = executor::Outcome::default();
    let req = executor::Request {
        model: &model_id,
        effort: job.effort,
        writes: job.writes,
        commands: &job.commands,
        protected: &protected,
        schema: &job.schema,
        product: job.product,
        dir: job.dir,
        system: job.system,
        prompt: job.prompt,
        env: job.env,
        readable: &readable,
        allow_extra_usage: job.allow_extra_usage,
        limit: job.limit.clone(),
        emit: job.emit,
    };
    let result = executor::run(kind, &req, &mut outcome, activity);
    report.usage.add(&Usage::from_exec(&outcome.usage));
    report.extra_usage |= outcome.extra_usage;
    report.denied.extend(outcome.denied);
    report.denied.extend(executor::tool_denials(job.dir));
    restore_protected(job.product, &originals, report)?;
    result?;
    if let Some(raw) = outcome.structured {
        report.outputs = Some(executor::validate_delivery(raw, &job.schema)?);
    }
    Ok(())
}

/// Antigravity cannot confine writes or commands to what a node declares.
fn agy_scope(writes: bool, commands: bool) -> Result<()> {
    ensure!(
        !writes && !commands,
        "Antigravity 无法把写入和命令限定在声明范围内，只能用于只读且没有命令的节点"
    );
    Ok(())
}

/// Other nodes' and roles' bodies in the product copy that this node's own
/// tools must not read: `workflows/*/nodes/**` and `roles/**/*.md`, except
/// what the node lists in `files`. They stay on disk for declared commands.
fn protected_files(product: &Path, allowed_files: &[String]) -> Result<Vec<PathBuf>> {
    let normalize = |rel: &str| {
        rel.replace('\\', "/")
            .trim_start_matches("./")
            .to_ascii_lowercase()
    };
    let allowed: BTreeSet<String> = allowed_files.iter().map(|p| normalize(p)).collect();
    let mut found = Vec::new();
    let workflows = product.join("workflows");
    if workflows.is_dir() {
        for workflow in fs::read_dir(&workflows)? {
            collect_files(&workflow?.path().join("nodes"), &mut found)?;
        }
    }
    let mut roles = Vec::new();
    collect_files(&product.join("roles"), &mut roles)?;
    found.extend(
        roles
            .into_iter()
            .filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))),
    );
    Ok(found
        .into_iter()
        .filter(|path| {
            let rel = path.strip_prefix(product).unwrap_or(path);
            !allowed.contains(&normalize(&rel.to_string_lossy()))
        })
        .collect())
}

/// Puts back protected files the agent changed, deleted or moved, and marks
/// the step as overreaching. The caller reverts the rest of the step's changes,
/// such as a moved copy.
fn restore_protected(
    product: &Path,
    originals: &[(Vec<u8>, PathBuf)],
    report: &mut Report,
) -> Result<()> {
    for (bytes, path) in originals {
        if fs::read(path).ok().as_ref() == Some(bytes) {
            continue;
        }
        fs::write(path, bytes)?;
        let rel = path.strip_prefix(product).unwrap_or(path);
        report.denied.push(format!(
            "越权：工作流控制文件 {} 被改动、删除或移走，已还原",
            rel.to_string_lossy().replace('\\', "/")
        ));
        report.tampered = true;
    }
    Ok(())
}

/// Copies of this step's materials in a directory that holds nothing else.
/// Official CLIs can only be given whole directories to read, and the
/// materials' own directories also hold other nodes' files. Pi reads the
/// originals as before.
pub(super) fn materials(
    executor: &str,
    model: &str,
    dir: &Path,
    inputs: &[Input],
) -> Result<Vec<Input>> {
    if executor::resolve(executor, model)?.0 == ExecutorKind::Pi {
        return Ok(inputs.to_vec());
    }
    let materials = dir.join("materials");
    fs::create_dir_all(&materials)?;
    inputs
        .iter()
        .enumerate()
        .map(|(index, input)| {
            let name = input.path.file_name().context("材料没有文件名")?;
            let copy = materials.join(format!("{}-{}", index + 1, name.to_string_lossy()));
            fs::copy(&input.path, &copy)?;
            Ok(Input {
                path: copy,
                ..input.clone()
            })
        })
        .collect()
}

fn collect_files(dir: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect_files(&entry.path(), found)?;
        } else {
            found.push(entry.path());
        }
    }
    Ok(())
}

fn run_pi(job: &Job, report: &mut Report, activity: &mut dyn FnMut(&str)) -> Result<()> {
    let tools = tools(job);
    let adapter = runtime::configure(job.model)?;
    let mut io = start(job, &tools, EXTENSION, &adapter)?;
    pi_turn(&mut io, job.prompt, job.emit, |event| {
        match event["type"].as_str() {
            Some("extension_ui_request") if status(event) == Some("extra_usage") => {
                report.extra_usage = true;
                bail!("开始使用额外用量，已中止这一步");
            }
            Some("tool_execution_start") => {
                let args = &event["args"];
                let detail = ["path", "name", "pattern"]
                    .iter()
                    .find_map(|key| args[*key].as_str())
                    .unwrap_or_default();
                let tool = event["toolName"].as_str().unwrap_or_default();
                activity(format!("{tool} {detail}").trim_end());
            }
            Some("tool_execution_end") => {
                let tool = event["toolName"].as_str().unwrap_or_default();
                if event["isError"] == true {
                    let text = event["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap_or_default();
                    if let Some(reason) = text.strip_prefix("WEFT_DENIED ") {
                        report.denied.push(reason.to_owned());
                    } else if !tools.contains(&tool) {
                        report.denied.push(format!("未授权的工具 {tool}"));
                    }
                } else if tool == "deliver" {
                    let outputs = event["result"]["details"]
                        .as_object()
                        .context("交付的内容格式有误")?;
                    report.outputs = Some(outputs.clone());
                }
            }
            Some("message_end") => {
                let usage = &event["message"]["usage"];
                let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                report.usage.add(&Usage {
                    input: count("input"),
                    output: count("output"),
                    cache_read: count("cacheRead"),
                    cache_write: count("cacheWrite"),
                    cost: usage["cost"]["total"].as_f64().unwrap_or(0.),
                });
            }
            _ => {}
        }
        Ok(None)
    })?;
    Ok(())
}

fn tools(job: &Job) -> Vec<&'static str> {
    let mut tools = vec!["read", "grep", "find", "ls", "deliver"];
    if job.writes {
        tools.extend(["edit", "write"]);
    }
    if !job.commands.is_empty() {
        tools.push("run_command");
    }
    tools
}

/// Starts Pi and returns once the extension that limits it has answered.
/// Nothing is sent to the model before that.
pub(super) fn start(
    job: &Job,
    tools: &[&str],
    extension_code: &str,
    adapter: &runtime::ModelConfig,
) -> Result<Pipe> {
    let model = format!("{}/{}", adapter.provider, adapter.model);
    if adapter.client.is_some() {
        fs::write(
            job.dir.join("gemini.mjs"),
            include_str!("../../assets/gemini.mjs"),
        )?;
    }
    let logs = job.dir.join("commands");
    fs::create_dir_all(&logs)?;
    let mut readable = job.readable.clone();
    readable.push(logs.clone());
    let extension = job.dir.join("weft-node.mjs");
    let config = job.dir.join("node.json");
    let system = job.dir.join("system.md");
    fs::write(&extension, extension_code)?;
    fs::write(&system, job.system)?;
    fs::write(
        &config,
        serde_json::to_string_pretty(&json!({
            "adapter": adapter,
            "login_dirs": inherited_login_dirs()
                .map(|(key, value)| (key, value.map(|v| v.to_string_lossy().into_owned())))
                .collect::<BTreeMap<_, _>>(),
            "tools": tools,
            "readable": readable,
            "commands": job.commands,
            "logs": logs,
            "schema": job.schema,
            "isolate_workflows": job.isolate_workflows,
            "allowed_files": job.allowed_files,
            "allow_extra_usage": job.allow_extra_usage,
        }))?,
    )?;

    let mut cmd = packaged_with_env("pi", job.env)?;
    cmd.env("WEFT_NODE_CONFIG", &config)
        .args(["--mode", "rpc", "--no-session"])
        .args(["--model", &model])
        .args(["--thinking", job.effort])
        // Nothing from the user's home, parent directories or the product may
        // reach the agent. The system prompt options also replace the
        // SYSTEM.md and APPEND_SYSTEM.md that --no-context-files leaves in.
        .args(["--no-context-files", "--no-extensions", "--no-skills"])
        .args(["--no-prompt-templates", "--no-themes", "--no-approve"])
        .arg("--system-prompt")
        .arg(&system)
        .args(["--append-system-prompt", ""])
        .args(["--tools", &tools.join(",")])
        .arg("-e")
        .arg(&extension);
    let mut io = Pipe::open(cmd, job.product, job.limit.clone())?;

    io.send(json!({"type":"get_state","id":"ready"}))?;
    let mut ready = false;
    loop {
        let event = io.next()?;
        if status(&event) == Some("ready") {
            ready = true;
        }
        if event["type"] == "response" {
            ensure!(ready, "Weft 的 Pi 扩展没有加载，没有发出任务");
            return Ok(io);
        }
    }
}

/// What the extension told the engine, if this event is such a message.
fn status(event: &Value) -> Option<&str> {
    (event["statusKey"] == "weft")
        .then(|| event["statusText"].as_str())
        .flatten()
}

/// What structured delivery takes for this node.
pub(super) fn schema(node: &Node) -> Value {
    let properties: Map<_, _> = node
        .gives
        .iter()
        .map(|(name, give)| {
            let field = match give {
                Give::Text(about) => json!({"type":"string","description":about}),
                Give::Choice { choices, about } => {
                    json!({"type":"string","enum":choices,"description":about})
                }
            };
            (name.clone(), field)
        })
        .collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": node.gives.keys().collect::<Vec<_>>(),
        "additionalProperties": false,
    })
}

/// A fresh read-only session. Uses the official CLI directly for real
/// subscription models, and transitional Pi RPC for offline `local/` tests.
pub(super) fn chat(
    product: &Path,
    model: &str,
    effort: &str,
    system: &str,
    prompt: &str,
    proposal: &'static str,
    schema: Value,
) -> Result<(String, Option<Value>)> {
    let (kind, model_id) = executor::resolve("auto", model)?;
    if kind == ExecutorKind::Pi {
        return chat_pi(product, model, effort, system, prompt, proposal, schema);
    }
    let provider_prefix = model.split('/').next().unwrap_or_default();
    runtime::preflight_for("auto", provider_prefix)?;

    let dir = tempfile::tempdir()?;
    let envelope_schema = json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["reply", proposal],
                "description": "普通回答选 reply；需要修改定义或新建工作流时选对应提案动作"
            },
            "text": {
                "type": "string",
                "description": "给用户的自然语言回复或提案摘要"
            },
            "proposal_json": {
                "type": "string",
                "description": "action 为 reply 时留空字符串；提交提案时填写符合提案 Schema 的 JSON 对象字符串"
            }
        },
        "required": ["action", "text", "proposal_json"],
        "additionalProperties": false
    });
    let full_system = format!(
        "{system}\n\n最终必须返回符合 JSON Schema 的对象：\n\
         - 普通回答：action=\"reply\"，text 写回答内容，proposal_json 写空字符串 \"\"。\n\
         - 提交提案：action=\"{proposal}\"，text 写改动说明，proposal_json 写符合以下 Schema 的 JSON 字符串：{schema}"
    );
    let empty_env = BTreeMap::new();
    let req = executor::Request {
        model: &model_id,
        effort,
        writes: false,
        commands: &BTreeMap::new(),
        protected: &[],
        schema: &envelope_schema,
        product,
        dir: dir.path(),
        system: &full_system,
        prompt,
        env: &empty_env,
        readable: &[],
        allow_extra_usage: false,
        limit: Limit {
            cancel: Default::default(),
            timeout: Duration::from_secs(600),
        },
        emit: &|_, _| Ok(()),
    };
    let mut outcome = executor::Outcome::default();
    executor::run(kind, &req, &mut outcome, &mut |_| {})?;
    let raw = outcome.structured.context("模型没有返回结构化对话结果")?;
    let fields = executor::validate_delivery(raw, &envelope_schema)?;
    let action = fields["action"].as_str().unwrap_or("reply");
    let text = fields["text"].as_str().unwrap_or_default().to_owned();
    if action == proposal {
        let raw_proposal = fields["proposal_json"].as_str().unwrap_or_default();
        let parsed: Value =
            serde_json::from_str(raw_proposal).context("提案 proposal_json 不是有效的 JSON")?;
        ensure!(parsed.is_object(), "提案必须是 JSON 对象");
        let summary = if text.trim().is_empty() {
            parsed["summary"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        } else {
            text
        };
        ensure!(!summary.trim().is_empty(), "模型没有返回提案摘要");
        return Ok((summary, Some(parsed)));
    }
    ensure!(!text.trim().is_empty(), "模型没有返回对话内容");
    Ok((text, None))
}

fn chat_pi(
    product: &Path,
    model: &str,
    effort: &str,
    system: &str,
    prompt: &str,
    proposal: &'static str,
    schema: Value,
) -> Result<(String, Option<Value>)> {
    let dir = tempfile::tempdir()?;
    let tools = ["read", "ls", "reply", proposal];
    let job = Job {
        executor: "pi",
        model,
        effort,
        writes: false,
        schema,
        product,
        dir: dir.path(),
        system,
        prompt,
        commands: BTreeMap::new(),
        env: &BTreeMap::new(),
        readable: vec![],
        isolate_workflows: false,
        allowed_files: vec![],
        allow_extra_usage: false,
        limit: Limit {
            cancel: Default::default(),
            timeout: Duration::from_secs(600),
        },
        emit: &|_, _| Ok(()),
    };
    let adapter = runtime::configure(model)?;
    let mut io = start(&job, &tools, EXTENSION, &adapter)?;
    let mut answer = None;
    let text = pi_turn(&mut io, prompt, job.emit, |event| {
        if status(event) == Some("extra_usage") {
            bail!("开始使用额外用量，已中止对话");
        }
        if event["type"] == "tool_execution_end" && event["isError"] != true {
            let tool = event["toolName"].as_str().unwrap_or_default();
            if tool == "reply" || tool == proposal {
                ensure!(answer.is_none(), "一次只能提交一条回复或提案");
                let details = &event["result"]["details"];
                let content = details[if tool == "reply" { "text" } else { "summary" }]
                    .as_str()
                    .context("回复格式有误")?;
                answer = Some((
                    content.to_owned(),
                    (tool == proposal).then(|| details.clone()),
                ));
            }
        }
        Ok(None)
    })?;
    let response = answer.unwrap_or((text, None));
    ensure!(!response.0.trim().is_empty(), "模型没有返回对话内容");
    Ok(response)
}
