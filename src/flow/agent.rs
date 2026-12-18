//! The only place that knows how Pi is started and limited. The rest of the
//! engine speaks in terms of a node's permissions and outputs.

use super::{
    definition::{Give, Kind, Node, Worker, Workflow},
    prompt,
};
use crate::{
    runner::{Limit, Pipe, packaged_with_env, pi_turn},
    runtime,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const EXTENSION: &str = include_str!("../../assets/pi-node.mjs");
/// The title of the dialog the extension opens to hand a job to a worker.
const DISPATCH: &str = "pinode-dispatch";
/// The longest a worker may take for one job.
const WORKER_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// What the workflow's agents need and this machine lacks.
pub(super) fn missing(workflow: &Workflow) -> Result<Vec<String>> {
    let mut providers = BTreeSet::new();
    for node in workflow.nodes.iter().filter(|n| n.kind == Kind::Agent) {
        let agent = workflow.agent(node)?;
        providers.extend(agent.model.split('/').next());
        providers.extend(
            agent
                .worker
                .iter()
                .filter_map(|w| w.model.split('/').next()),
        );
    }
    if providers.is_empty() {
        return Ok(vec![]);
    }
    if let Err(error) = runtime::require_pi() {
        return Ok(vec![format!("需要 Pi 1.6.1：{error}")]);
    }
    Ok(providers
        .into_iter()
        .filter_map(|name| runtime::preflight(name).err().map(|e| e.to_string()))
        .collect())
}

pub(super) struct Job<'a> {
    pub emit: &'a dyn Fn(&str, Value) -> Result<()>,
    pub model: &'a str,
    pub effort: &'a str,
    /// Who takes the jobs this agent hands out. `None` means it has no
    /// `dispatch` tool.
    pub worker: Option<&'a Worker>,
    pub writes: bool,
    /// What `deliver` takes.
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
}

#[derive(Serialize)]
struct WorkerUsage {
    model: String,
    #[serde(flatten)]
    usage: Usage,
}

#[derive(Default)]
pub(super) struct Report {
    pub outputs: Option<Map<String, Value>>,
    pub denied: Vec<String>,
    /// What the agent itself used, not its workers.
    pub usage: Usage,
    workers: Vec<WorkerUsage>,
    pub extra_usage: bool,
}

impl Report {
    /// The figures stored for the step: the sum over the agent and all its
    /// workers, and what each worker used on its own.
    pub fn usage_json(&self) -> Value {
        let mut total = Usage::default();
        total.add(&self.usage);
        for worker in &self.workers {
            total.add(&worker.usage);
        }
        let mut usage = json!(total);
        if !self.workers.is_empty() {
            usage["workers"] = json!(self.workers);
        }
        usage
    }
}

/// Runs the node once. `report` is filled in even when this returns an error,
/// which means the node was cut short rather than that it did poor work.
pub(super) fn run(job: &Job, report: &mut Report, activity: &mut dyn FnMut(&str)) -> Result<()> {
    let started = Instant::now();
    let tools = tools(job);
    let adapter = runtime::configure(job.model)?;
    let mut io = start(job, &tools, EXTENSION, &adapter)?;
    pi_turn(&mut io, job.prompt, job.emit, |event| {
        match event["type"].as_str() {
            Some("extension_ui_request") if status(event) == Some("extra_usage") => {
                report.extra_usage = true;
                bail!("开始使用额外用量，已中止这一步");
            }
            Some("extension_ui_request")
                if event["method"] == "editor" && event["title"] == DISPATCH =>
            {
                let request = event["prefill"].as_str().unwrap_or_default();
                return hand_over(job, report, request, started, activity).map(Some);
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
                    if let Some(reason) = text.strip_prefix("PINODE_DENIED ") {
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

/// Runs one worker for a job the agent handed out and returns what goes back
/// to the agent: `{"ok": bool, "text": ...}`. A worker that fails only fails
/// its job, so the agent hears why. Running into extra usage or a stop from the
/// user ends the whole step instead.
fn hand_over(
    job: &Job,
    report: &mut Report,
    request: &str,
    started: Instant,
    activity: &mut dyn FnMut(&str),
) -> Result<String> {
    let answer = |ok: bool, text: &str| Ok(json!({"ok": ok, "text": text}).to_string());
    let Some(worker) = job.worker else {
        return answer(false, "这个节点没有工人");
    };
    let request: Value = serde_json::from_str(request).unwrap_or_default();
    let task = request["task"].as_str().unwrap_or_default().trim();
    if task.is_empty() {
        return answer(false, "task 不能为空");
    }
    let writes = request["writes"].as_bool().unwrap_or(false);
    if writes && !job.writes {
        return answer(false, "这个节点不能修改文件，工人也不能");
    }
    let mut commands = BTreeMap::new();
    for name in request["commands"].as_array().into_iter().flatten() {
        let name = name.as_str().unwrap_or_default();
        let Some((name, argv)) = job.commands.get_key_value(name) else {
            return answer(false, &format!("命令 {name} 不在这个节点的授权里"));
        };
        commands.insert(*name, argv.clone());
    }
    let remaining = job.limit.timeout.saturating_sub(started.elapsed());
    ensure!(!remaining.is_zero(), "节点已超时，没有派活");

    let number = report.workers.len() + 1;
    let dir = job.dir.join("workers").join(number.to_string());
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("task.md"), task)?;
    let system = prompt::worker_system(writes, commands.keys().copied());
    let mut inner = Report::default();
    let outcome = run(
        &Job {
            emit: &|kind, mut payload| {
                payload["worker"] = json!(number);
                (job.emit)(kind, payload)
            },
            model: &worker.model,
            effort: &worker.effort,
            worker: None,
            writes,
            schema: json!({
                "type": "object",
                "properties": {"result": {"type": "string", "description": "做了什么、结果如何，以及需要主管知道的问题"}},
                "required": ["result"],
                "additionalProperties": false,
            }),
            product: job.product,
            dir: &dir,
            system: &system,
            prompt: task,
            commands,
            env: job.env,
            readable: job.readable.clone(),
            allow_extra_usage: job.allow_extra_usage,
            limit: Limit {
                cancel: job.limit.cancel.clone(),
                timeout: remaining.min(WORKER_TIMEOUT),
            },
        },
        &mut inner,
        &mut |text| activity(&format!("工人 {number} · {text}")),
    );
    report.workers.push(WorkerUsage {
        model: worker.model.clone(),
        usage: inner.usage,
    });
    report
        .denied
        .extend(inner.denied.iter().map(|d| format!("工人 {number}：{d}")));
    if inner.extra_usage {
        report.extra_usage = true;
        bail!("工人开始使用额外用量，已中止这一步");
    }
    if let Err(error) = outcome {
        ensure!(!job.limit.cancel.load(Ordering::Relaxed), "用户已停止任务");
        return answer(false, &format!("工人没有完成：{error:#}"));
    }
    let Some(result) = inner.outputs.as_ref().and_then(|o| o["result"].as_str()) else {
        return answer(false, "工人没有交出结果");
    };
    fs::write(dir.join("result.md"), result)?;
    answer(true, result)
}

fn tools(job: &Job) -> Vec<&'static str> {
    let mut tools = vec!["read", "grep", "find", "ls", "deliver"];
    if job.writes {
        tools.extend(["edit", "write"]);
    }
    if !job.commands.is_empty() {
        tools.push("run_command");
    }
    if job.worker.is_some() {
        tools.push("dispatch");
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
    let extension = job.dir.join("pi-node.mjs");
    let config = job.dir.join("node.json");
    let system = job.dir.join("system.md");
    fs::write(&extension, extension_code)?;
    fs::write(&system, job.system)?;
    fs::write(
        &config,
        serde_json::to_string_pretty(&json!({
            "adapter": adapter,
            "tools": tools,
            "readable": readable,
            "commands": job.commands,
            "logs": logs,
            "schema": job.schema,
            "dispatch": job.worker.is_some(),
            "allow_extra_usage": job.allow_extra_usage,
        }))?,
    )?;

    let mut cmd = packaged_with_env("pi", job.env)?;
    cmd.env("PINODE_NODE_CONFIG", &config)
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
            ensure!(ready, "PiNode 的 Pi 扩展没有加载，没有发出任务");
            return Ok(io);
        }
    }
}

/// What the extension told the engine, if this event is such a message.
fn status(event: &Value) -> Option<&str> {
    (event["statusKey"] == "pinode")
        .then(|| event["statusText"].as_str())
        .flatten()
}

/// What `deliver` takes for this node.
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

/// A fresh read-only Pi session. No workflow environment, commands, workers,
/// arbitrary file grants or overage opt-in are inherited from execution.
pub(super) fn chat(
    product: &Path,
    model: &str,
    system: &str,
    prompt: &str,
    proposal: &'static str,
    schema: Value,
) -> Result<(String, Option<Value>)> {
    let dir = tempfile::tempdir()?;
    let tools = ["read", "ls", "reply", proposal];
    let job = Job {
        model,
        effort: "off",
        worker: None,
        writes: false,
        schema,
        product,
        dir: dir.path(),
        system,
        prompt,
        commands: BTreeMap::new(),
        env: &BTreeMap::new(),
        readable: vec![],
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
