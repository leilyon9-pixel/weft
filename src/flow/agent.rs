//! The only place that knows how Pi is started and limited. The rest of the
//! engine speaks in terms of a node's permissions and outputs.

use super::definition::{Agent, Give, Kind, Node, Workflow};
use crate::runner::{Limit, Pipe, packaged, pi_turn};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const EXTENSION: &str = include_str!("../../assets/pi-node.mjs");
/// Isolation and limits rest on this version's options and extension events.
/// Run tests/flow.rs before moving to another one.
const PI_VERSION: &str = "1.6.1";

/// What the workflow's agents need and this machine lacks.
pub(super) fn missing(workflow: &Workflow) -> Result<Vec<String>> {
    let mut providers = BTreeSet::new();
    for node in workflow.nodes.iter().filter(|n| n.kind == Kind::Agent) {
        providers.extend(workflow.agent(node)?.model.split('/').next());
    }
    if providers.is_empty() {
        return Ok(vec![]);
    }
    let version = packaged("pi")?
        .arg("--version")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    if version != PI_VERSION {
        let found = if version.is_empty() {
            "没有找到"
        } else {
            &version
        };
        return Ok(vec![format!(
            "Pi 需要 {PI_VERSION}，现在是 {found}。按 README 的命令安装"
        )]);
    }
    let mut missing = Vec::new();
    for provider in providers {
        let ready = packaged("pi")?
            .args(["auth", "check", "--provider", provider])
            .output()?
            .status
            .success();
        if !ready {
            missing.push(format!(
                "Pi 没有登录 {provider}：运行 pi auth login {provider}"
            ));
        }
    }
    Ok(missing)
}

pub(super) struct Job<'a> {
    pub node: &'a Node,
    pub agent: &'a Agent,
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

#[derive(Default)]
pub(super) struct Report {
    pub outputs: Option<Map<String, Value>>,
    pub denied: Vec<String>,
    pub usage: Usage,
    pub extra_usage: bool,
}

/// Runs the node once. `report` is filled in even when this returns an error,
/// which means the node was cut short rather than that it did poor work.
pub(super) fn run(job: &Job, report: &mut Report, mut activity: impl FnMut(&str)) -> Result<()> {
    let tools = tools(job);
    let mut io = start(job, &tools, EXTENSION)?;
    pi_turn(&mut io, job.prompt, |event| {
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
                let total = &mut report.usage;
                total.input += count("input");
                total.output += count("output");
                total.cache_read += count("cacheRead");
                total.cache_write += count("cacheWrite");
                total.cost += usage["cost"]["total"].as_f64().unwrap_or(0.);
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(())
}

fn tools(job: &Job) -> Vec<&'static str> {
    let mut tools = vec!["read", "grep", "find", "ls", "deliver"];
    if job.node.writes {
        tools.extend(["edit", "write"]);
    }
    if !job.commands.is_empty() {
        tools.push("run_command");
    }
    tools
}

/// Starts Pi and returns once the extension that limits it has answered.
/// Nothing is sent to the model before that.
pub(super) fn start(job: &Job, tools: &[&str], extension_code: &str) -> Result<Pipe> {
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
            "tools": tools,
            "readable": readable,
            "commands": job.commands,
            "logs": logs,
            "schema": schema(job.node),
            "allow_extra_usage": job.allow_extra_usage,
        }))?,
    )?;

    let mut cmd = packaged("pi")?;
    cmd.envs(job.env)
        .env("PINODE_NODE_CONFIG", &config)
        .args(["--mode", "rpc", "--no-session"])
        .args(["--model", &job.agent.model])
        .args(["--thinking", &job.agent.effort])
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

fn schema(node: &Node) -> Value {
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
