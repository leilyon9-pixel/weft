use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const REQUIREMENT: &str = "run.requirement";
pub const CHANGES: &str = "changes";
pub const LOG: &str = "log";
pub const COMMENT: &str = "comment";
const CACHE: &str = "cache";
const EFFORTS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    format: u32,
    pub name: String,
    agent: Option<Agent>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub commands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub requires: Vec<Requirement>,
    pub nodes: Vec<Node>,
    #[serde(skip)]
    dir: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    executor: String,
    pub model: String,
    pub effort: String,
    /// Takes the concrete jobs the node's agent hands out. Without one the
    /// agent does everything itself.
    pub worker: Option<Worker>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub model: String,
    pub effort: String,
}

/// What is wrong with a model and its effort, if anything.
fn model_problems(model: &str, effort: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if !model
        .split_once('/')
        .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty())
    {
        problems.push("模型需要写成 提供方/模型".into());
    }
    if !EFFORTS.contains(&effort) {
        problems.push(format!("强度只能是 {}", EFFORTS.join("、")));
    }
    problems
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub name: String,
    pub run: Vec<String>,
    pub fix: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Agent,
    Command,
    Human,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub writes: bool,
    #[serde(default)]
    pub gives: BTreeMap<String, Give>,
    #[serde(default)]
    pub pass: BTreeMap<String, String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub run: Vec<String>,
    pub timeout_minutes: Option<u64>,
    pub on_fail: Option<OnFail>,
    agent: Option<Agent>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Give {
    Text(String),
    Choice { choices: Vec<String>, about: String },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OnFail {
    pub goto: String,
    pub max: u64,
    #[serde(default)]
    pub send: Vec<String>,
}

impl Node {
    /// Names of everything this node hands over, including built-in outputs.
    fn outputs(&self) -> Vec<&str> {
        let mut names: Vec<_> = self.gives.keys().map(String::as_str).collect();
        match self.kind {
            Kind::Agent => {}
            Kind::Command => names.push(LOG),
            Kind::Human => names.push(COMMENT),
        }
        if self.writes {
            names.push(CHANGES);
        }
        names
    }
}

/// `{node.output}` and `{cache}` references inside a command or env value.
fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}'))
        .map(|(name, _)| name)
        .filter(|name| *name == CACHE || split_ref(name).is_some())
}

pub fn split_ref(name: &str) -> Option<(&str, &str)> {
    name.split_once('.')
        .filter(|(node, output)| valid_id(node) && valid_id(output))
}

fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Workflow {
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("workflow.json");
        let text =
            fs::read_to_string(&file).with_context(|| format!("无法读取 {}", file.display()))?;
        let mut workflow: Self =
            serde_json::from_str(&text).with_context(|| format!("{} 格式有误", file.display()))?;
        workflow.dir = dir.to_owned();
        let problems = workflow.problems();
        if !problems.is_empty() {
            bail!("工作流定义有误：\n- {}", problems.join("\n- "));
        }
        Ok(workflow)
    }

    pub fn node(&self, id: &str) -> Result<&Node> {
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .with_context(|| format!("工作流没有节点 {id}"))
    }

    pub fn agent<'a>(&'a self, node: &'a Node) -> Result<&'a Agent> {
        node.agent
            .as_ref()
            .or(self.agent.as_ref())
            .with_context(|| format!("节点 {} 没有指定 agent", node.id))
    }

    pub fn instructions(&self, node: &Node) -> Result<String> {
        let file = self.dir.join("nodes").join(format!("{}.md", node.id));
        fs::read_to_string(&file).with_context(|| format!("无法读取 {}", file.display()))
    }

    /// Everything that decides how a node behaves, for telling whether an
    /// earlier result still matches the definition.
    pub fn node_text(&self, node: &Node) -> Result<String> {
        let commands: BTreeMap<_, _> = node
            .commands
            .iter()
            .chain(&node.run)
            .map(|name| (name, &self.commands[name]))
            .collect();
        let agent = match node.kind {
            Kind::Agent => Some(self.agent(node)?),
            _ => None,
        };
        Ok(format!(
            "{}\n{}",
            serde_json::to_string(&(node, agent, commands, &self.env))?,
            self.instructions(node)?
        ))
    }

    /// Nodes this one reads from directly.
    pub fn sources<'a>(&'a self, node: &'a Node) -> BTreeSet<&'a str> {
        node.reads
            .iter()
            .filter(|r| *r != REQUIREMENT)
            .filter_map(|r| split_ref(r))
            .map(|(id, _)| id)
            .collect()
    }

    /// The node and everything it depends on.
    fn upstream<'a>(&'a self, node: &'a Node) -> BTreeSet<&'a str> {
        let mut found = BTreeSet::from([node.id.as_str()]);
        let mut pending = vec![node];
        while let Some(next) = pending.pop() {
            for id in self.sources(next) {
                if found.insert(id) {
                    pending.extend(self.nodes.iter().find(|n| n.id == id));
                }
            }
        }
        found
    }

    /// Execution order: every node after the ones it reads from, otherwise in
    /// the order written. Nodes on a cycle are left out.
    pub fn order(&self) -> Vec<&Node> {
        let mut order: Vec<&Node> = Vec::new();
        while let Some(next) = self.nodes.iter().find(|n| {
            !order.iter().any(|done| done.id == n.id)
                && self
                    .sources(n)
                    .iter()
                    .all(|id| order.iter().any(|done| done.id == *id))
        }) {
            order.push(next);
        }
        order
    }

    fn resolves(&self, name: &str) -> bool {
        name == REQUIREMENT
            || split_ref(name).is_some_and(|(id, output)| {
                self.nodes
                    .iter()
                    .any(|n| n.id == id && n.outputs().contains(&output))
            })
    }

    fn problems(&self) -> Vec<String> {
        let mut found = Vec::new();
        if self.format != 1 {
            found.push(format!("不支持格式版本 {}", self.format));
        }
        if self.nodes.is_empty() {
            found.push("没有节点".into());
        }
        for (name, argv) in &self.commands {
            if argv.is_empty() {
                found.push(format!("命令 {name} 为空"));
            }
        }
        for (name, value) in &self.env {
            if placeholders(value).any(|p| p != CACHE) {
                found.push(format!("环境变量 {name} 只能引用 {{cache}}"));
            }
        }
        for r in &self.requires {
            if r.run.is_empty() {
                found.push(format!("前置条件“{}”没有检查命令", r.name));
            }
        }
        let mut seen = BTreeSet::new();
        for node in &self.nodes {
            if !seen.insert(&node.id) {
                found.push(format!("节点 {} 重复", node.id));
            }
            self.node_problems(node, |text| {
                found.push(format!("节点 {}：{text}", node.id));
            });
        }
        // Unresolved reads are reported above and would also break the order.
        if found.is_empty() {
            let order = self.order();
            let looped: Vec<_> = self
                .nodes
                .iter()
                .filter(|n| !order.iter().any(|o| o.id == n.id))
                .map(|n| n.id.as_str())
                .collect();
            if !looped.is_empty() {
                found.push(format!("这些节点互相依赖：{}", looped.join("、")));
            }
        }
        found
    }

    fn node_problems(&self, node: &Node, mut report: impl FnMut(String)) {
        if !valid_id(&node.id) || node.id == "run" {
            report("名字只能用字母、数字、- 和 _，且不能叫 run".into());
        }
        if let Err(e) = self.instructions(node) {
            report(format!("{e:#}"));
        }
        for name in &node.reads {
            if !self.resolves(name) {
                report(format!("读取的 {name} 不存在"));
            }
        }
        for name in node.commands.iter().chain(&node.run) {
            let Some(argv) = self.commands.get(name) else {
                report(format!("命令 {name} 没有定义"));
                continue;
            };
            for used in argv.iter().flat_map(|a| placeholders(a)) {
                if used == CACHE {
                    continue;
                }
                if node.kind == Kind::Agent {
                    report(format!("命令 {name} 引用了 {used}，不能授权给 agent"));
                } else if !node.reads.iter().any(|r| r == used) {
                    report(format!("命令 {name} 引用了 {used}，需要写进 reads"));
                }
            }
        }
        match node.kind {
            Kind::Agent => {
                match self.agent(node) {
                    Ok(agent) => {
                        if agent.executor != "pi" {
                            report(format!("不支持执行器 {}", agent.executor));
                        }
                        for problem in model_problems(&agent.model, &agent.effort) {
                            report(problem);
                        }
                        if let Some(worker) = &agent.worker {
                            for problem in model_problems(&worker.model, &worker.effort) {
                                report(format!("工人：{problem}"));
                            }
                        }
                    }
                    Err(e) => report(format!("{e:#}")),
                }
                if node.gives.is_empty() {
                    report("没有写要交出什么".into());
                }
                if !node.run.is_empty() {
                    report("agent 节点用 commands 授权命令，不用 run".into());
                }
            }
            Kind::Command | Kind::Human => {
                if !node.gives.is_empty()
                    || !node.pass.is_empty()
                    || !node.commands.is_empty()
                    || !node.files.is_empty()
                    || node.agent.is_some()
                {
                    report("gives、pass、commands、files 和 agent 只用于 agent 节点".into());
                }
                if node.kind == Kind::Command && node.run.is_empty() {
                    report("没有写要运行的命令".into());
                }
                if node.kind == Kind::Human
                    && (!node.run.is_empty() || node.writes || node.timeout_minutes.is_some())
                {
                    report("人工节点不能写 run、writes 和 timeout_minutes".into());
                }
            }
        }
        for (name, give) in &node.gives {
            if !valid_id(name) || name == CHANGES {
                report(format!("产出不能叫 {name}"));
            }
            if matches!(give, Give::Choice { choices, .. } if choices.is_empty()) {
                report(format!("产出 {name} 没有可选值"));
            }
        }
        for (name, value) in &node.pass {
            match node.gives.get(name) {
                None => report(format!("通过条件用到的 {name} 不在产出里")),
                Some(Give::Choice { choices, .. }) if !choices.contains(value) => {
                    report(format!("通过条件 {name} 不可能等于 {value}"));
                }
                Some(_) => {}
            }
        }
        if node.timeout_minutes == Some(0) {
            report("超时至少 1 分钟".into());
        }
        if let Some(back) = &node.on_fail {
            let upstream = self.upstream(node);
            if !upstream.contains(back.goto.as_str()) {
                report(format!(
                    "不通过时只能回到它自己或上游节点，不能回到 {}",
                    back.goto
                ));
            }
            if back.max == 0 {
                report("回边次数至少为 1".into());
            }
            for name in &back.send {
                if !self.resolves(name)
                    || split_ref(name).is_some_and(|(id, _)| id != "run" && !upstream.contains(id))
                {
                    report(format!("反馈 {name} 不是它自己或上游的产出"));
                }
            }
        }
    }
}

/// Replaces `{name}` references using `value`.
pub fn fill(text: &str, value: impl Fn(&str) -> Result<String>) -> Result<String> {
    let mut filled = text.to_owned();
    for name in placeholders(text) {
        filled = filled.replace(&format!("{{{name}}}"), &value(name)?);
    }
    Ok(filled)
}
