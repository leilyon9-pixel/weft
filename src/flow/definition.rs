use super::layout::Layout;
use crate::{effort, files, service_tier};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const REQUIREMENT: &str = "run.requirement";
/// The item of the list the loop is at, for the steps inside the loop.
pub const ITEM: &str = "run.item";
pub const CHANGES: &str = "changes";
pub const LOG: &str = "log";
pub const COMMENT: &str = "comment";
pub const CONSTRAINTS: &str = "constraints";
const CACHE: &str = "cache";

#[derive(Clone, Deserialize, Serialize)]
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
    /// A run may revise its own plan after repeated failures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replan: bool,
    pub nodes: Vec<Node>,
    #[serde(skip)]
    pub bodies: BTreeMap<String, String>,
}

fn default_executor() -> String {
    "auto".into()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    #[serde(default = "default_executor")]
    pub executor: String,
    pub model: String,
    pub effort: String,
    #[serde(
        default = "service_tier::follow",
        skip_serializing_if = "service_tier::is_follow"
    )]
    pub service_tier: String,
}

impl Agent {
    /// A tier goes back to `follow` once the model cannot take one.
    pub(super) fn drop_unsupported_tier(&mut self) {
        if !service_tier::supports(&self.executor, &self.model) {
            self.service_tier = service_tier::follow();
        }
    }

    /// The executor to run `model` with: this one if it can, else whichever
    /// the model's provider calls for.
    pub fn executor_for(&self, model: &str) -> &str {
        match crate::runtime::executor::resolve(&self.executor, model) {
            Ok(_) => &self.executor,
            Err(_) => "auto",
        }
    }

    fn set_model(&mut self, model: &str) {
        self.executor = self.executor_for(model).to_owned();
        self.model = model.to_owned();
        self.drop_unsupported_tier();
    }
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
    if !effort::ALL.iter().any(|(level, _)| *level == effort) {
        let known = effort::ALL.map(|(level, _)| level);
        problems.push(format!("强度只能是 {}", known.join("、")));
    }
    problems
}

#[derive(Clone, Deserialize, Serialize)]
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

#[derive(Clone, Deserialize, Serialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<End>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub run: Vec<String>,
    pub timeout_minutes: Option<u64>,
    pub on_fail: Option<OnFail>,
    /// Ends a loop over a list: once this node passes, the steps from `goto` to
    /// here are done again for the next item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub each: Option<Each>,
    agent: Option<Agent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bind: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub knowledge: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Give {
    Text(String),
    Choice { choices: Vec<String>, about: String },
    Image { image: String },
    Number { number: String },
    /// Text items a loop can go through one at a time.
    Items { list: String },
}

impl Give {
    pub fn about(&self) -> &str {
        match self {
            Give::Text(about)
            | Give::Choice { about, .. }
            | Give::Image { image: about }
            | Give::Number { number: about }
            | Give::Items { list: about } => about,
        }
    }
}

/// The loop a node ends: over the items of the output `list`, starting at the
/// node `goto`.
#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Each {
    pub list: String,
    pub goto: String,
}

/// Finishes the run, as done, when the choice `when` is one of `is`. The text
/// output `reason` says why.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct End {
    pub when: String,
    pub is: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OnFail {
    pub goto: String,
    pub max: u64,
    #[serde(default)]
    pub send: Vec<String>,
    /// A round that scores worse than the best is undone before going back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_best: Option<KeepBest>,
}

/// The score rounds are told apart by: a number output of the node itself.
#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeepBest {
    pub by: String,
    #[serde(default)]
    pub better: Better,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Better {
    #[default]
    Higher,
    Lower,
}

impl Node {
    /// Creates an empty node shell ready for `Workflow::add_node`.
    pub fn new(id: impl Into<String>, title: impl Into<String>, kind: Kind) -> Self {
        let mut gives = BTreeMap::new();
        if kind == Kind::Agent {
            gives.insert("result".into(), Give::Text("本节点主要产出".into()));
        }
        Self {
            id: id.into(),
            title: title.into(),
            kind,
            reads: vec![REQUIREMENT.into()],
            files: Vec::new(),
            writes: false,
            gives,
            pass: BTreeMap::new(),
            end: None,
            commands: Vec::new(),
            run: Vec::new(),
            timeout_minutes: None,
            on_fail: None,
            each: None,
            agent: None,
            role: None,
            bind: BTreeMap::new(),
            knowledge: BTreeMap::new(),
        }
    }

    fn ensure_free_output(&self, name: &str) -> Result<()> {
        ensure!(valid_id(name) && name != CHANGES, "产出不能叫 {name}");
        ensure!(
            !self.outputs().contains(&name),
            "节点 {} 已有产出 {name}",
            self.id
        );
        Ok(())
    }

    /// Whether this node names its own model.
    pub fn has_agent(&self) -> bool {
        self.agent.is_some()
    }

    /// Names of everything this node hands over, including built-in outputs.
    fn outputs(&self) -> Vec<&str> {
        let mut names: Vec<_> = self.gives.keys().map(String::as_str).collect();
        match self.kind {
            Kind::Agent => {}
            Kind::Command => names.push(LOG),
            Kind::Human => {
                names.push(COMMENT);
                names.push(CONSTRAINTS);
            }
        }
        if self.writes {
            names.push(CHANGES);
        }
        names
    }
}

/// The nodes whose outputs `node` reads.
fn read_sources(node: &Node) -> BTreeSet<&str> {
    node.reads
        .iter()
        .filter(|r| *r != REQUIREMENT && *r != ITEM)
        .filter_map(|r| split_ref(r))
        .map(|(id, _)| id)
        .collect()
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

/// A complete, editable bundle. Edges are display data, never an input to scheduling.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowView {
    pub workflow: Workflow,
    pub bodies: BTreeMap<String, String>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// Filled by `flow view` only, and ignored when the view is saved.
    #[serde(default, skip_serializing_if = "Layout::is_empty")]
    pub layout: Layout,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub back: bool,
    #[serde(default)]
    pub items: Vec<String>,
}

impl WorkflowView {
    pub fn into_workflow(mut self) -> Result<Workflow> {
        self.workflow.bodies = self.bodies;
        self.workflow.validate()?;
        Ok(self.workflow)
    }
}

/// The kind of line `Workflow::link` drew.
#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    Data,
    Return,
}

/// The setting something is wrong with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// The node or workflow as a whole.
    Node,
    Body,
    Model,
    Reads,
    Gives,
    Pass,
    /// The commands a node runs or may run.
    Commands,
    /// The definition of one command.
    Command(String),
    Timeout,
    Return,
    /// An input slot of the shared role.
    Bind(String),
    /// A knowledge slot of the shared role.
    Knowledge(String),
}

/// Something that keeps a definition from being saved.
#[derive(Clone, Debug)]
pub struct Issue {
    /// The node it is about, if it is about one.
    pub node: Option<String>,
    pub message: String,
    /// Which of the node's settings it is about.
    pub part: Part,
    /// The graph itself would be broken, so an edit causing this is refused.
    /// Anything else is something not filled in yet.
    pub structural: bool,
}

/// Fails with every listed issue at once.
fn refuse(issues: Vec<Issue>) -> Result<()> {
    if issues.is_empty() {
        return Ok(());
    }
    let messages: Vec<_> = issues.into_iter().map(|i| i.message).collect();
    bail!("工作流定义有误：\n- {}", messages.join("\n- "));
}

// Coordinate local readers with publication across processes, including
// readers of read-only shared directories. No lock files in the Git project.
pub(super) fn definition_lock(write: bool) -> Result<fs::File> {
    let home = crate::sys::data_dir()?;
    fs::create_dir_all(&home)?;
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("definitions.lock"))?;
    if write {
        fs2::FileExt::lock_exclusive(&lock)?;
    } else {
        fs2::FileExt::lock_shared(&lock)?;
    }
    Ok(lock)
}

const PREVIOUS: &str = ".weft-previous";

#[derive(Serialize)]
pub struct WorkflowEntry {
    pub path: PathBuf,
    pub name: String,
    pub error: Option<String>,
}

/// A broken definition stays visible without hiding its neighbours.
pub fn discover(project: &Path) -> Result<Vec<WorkflowEntry>> {
    let root = project.join("workflows");
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if !path.join("workflow.json").is_file() {
            continue;
        }
        let (name, error) = match Workflow::load(&path) {
            Ok(w) => (w.name, None),
            Err(e) => (
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                Some(format!("{e:#}")),
            ),
        };
        found.push(WorkflowEntry { path, name, error });
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

#[derive(Default, Clone)]
pub struct NodeEdit {
    pub title: Option<String>,
    pub body: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub writes: Option<bool>,
    pub gives: Option<BTreeMap<String, Give>>,
    pub pass: Option<BTreeMap<String, String>>,
    pub commands: Option<Vec<String>>,
    pub run: Option<Vec<String>>,
    /// Drops the node's own agent so it follows the workflow's again.
    pub default_agent: bool,
    pub reads: Option<Vec<String>>,
    pub files: Option<Vec<String>>,
    /// `Some(None)` removes the limit.
    pub timeout_minutes: Option<Option<u64>>,
    pub bind: Option<BTreeMap<String, String>>,
    pub knowledge: Option<BTreeMap<String, String>>,
}

/// What removing a node changed in the others.
#[derive(Debug, Serialize)]
pub struct Removal {
    /// Nodes that lost a reference.
    pub affected: Vec<String>,
    /// Those among them that lost their return edge.
    pub cleared_back_edges: Vec<String>,
}

/// Keeps a list in step with the slots that feed it: entries no slot names any
/// more leave, new ones join.
fn follow_slots(
    list: &mut Vec<String>,
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) {
    list.retain(|item| !old.values().any(|v| v == item) || new.values().any(|v| v == item));
    for item in new.values() {
        if !list.contains(item) {
            list.push(item.clone());
        }
    }
}

impl Workflow {
    /// Creates a minimal valid editable workflow under `<project>/workflows/<name>/`.
    pub fn create_blank(project: &Path, name: &str, model: &str, effort: &str) -> Result<PathBuf> {
        effort::check("auto", model, effort)?;
        ensure!(
            !name.trim().is_empty()
                && !name.contains(['/', '\\', ':'])
                && !matches!(name, "." | ".." | ".git"),
            "工作流名称需要是单个目录名"
        );
        let mut gives = BTreeMap::new();
        gives.insert("result".into(), Give::Text("节点输出正文".into()));
        let node = Node {
            id: "step1".into(),
            title: "步骤一".into(),
            kind: Kind::Agent,
            reads: vec![REQUIREMENT.into()],
            files: Vec::new(),
            writes: false,
            gives,
            pass: BTreeMap::new(),
            end: None,
            commands: Vec::new(),
            run: Vec::new(),
            timeout_minutes: None,
            on_fail: None,
            each: None,
            agent: None,
            role: None,
            bind: BTreeMap::new(),
            knowledge: BTreeMap::new(),
        };
        let mut bodies = BTreeMap::new();
        bodies.insert(
            "step1".into(),
            "阅读本次需求并结合工程代码，输出清晰的结果。\n".into(),
        );
        let workflow = Self {
            format: 1,
            name: name.to_owned(),
            agent: Some(Agent {
                executor: "auto".into(),
                model: model.to_owned(),
                effort: effort.to_owned(),
                service_tier: service_tier::follow(),
            }),
            env: BTreeMap::new(),
            commands: BTreeMap::new(),
            requires: Vec::new(),
            replan: false,
            nodes: vec![node],
            bodies,
        };
        workflow.write_project(project, true)
    }

    /// Lists all selectable upstream output references (`run.requirement` and `<node>.<out>`).
    pub fn available_outputs(&self, exclude_node: Option<&str>) -> Vec<String> {
        let mut refs = vec![REQUIREMENT.to_owned()];
        for node in &self.nodes {
            if exclude_node.is_some_and(|ex| ex == node.id) {
                continue;
            }
            for out in node.outputs() {
                refs.push(format!("{}.{out}", node.id));
            }
        }
        refs
    }

    /// Lists all outputs declared or built-in on a single node.
    pub fn node_outputs(&self, id: &str) -> Result<Vec<String>> {
        let node = self.node(id)?;
        Ok(node.outputs().into_iter().map(str::to_owned).collect())
    }

    /// `id` can name a node: well formed and not taken by one other than `except`.
    fn ensure_free_id(&self, id: &str, except: Option<&str>) -> Result<()> {
        ensure!(
            valid_id(id) && id != "run",
            "节点 ID 只能用字母、数字、- 和 _，且不能叫 run"
        );
        ensure!(
            !self
                .nodes
                .iter()
                .any(|n| Some(n.id.as_str()) != except && n.id.eq_ignore_ascii_case(id)),
            "节点 {id} 已存在"
        );
        Ok(())
    }

    fn node_mut(&mut self, id: &str) -> Result<&mut Node> {
        self.nodes
            .iter_mut()
            .find(|n| n.id == id)
            .with_context(|| format!("找不到节点 {id}"))
    }

    /// Adds a brand new inline node. What it still needs filling in is left to
    /// `issues` and to saving.
    pub fn add_node(&mut self, node: Node, body: String) -> Result<()> {
        self.ensure_free_id(&node.id, None)?;
        ensure!(!body.trim().is_empty(), "节点提示词正文不能为空");
        let id = node.id.clone();
        self.nodes.push(node);
        self.bodies.insert(id, body);
        self.ensure_sound()
    }

    /// Instantiates a shared role (`<id>@<ver>`) as a new node in this workflow.
    #[allow(clippy::too_many_arguments)]
    pub fn add_role_node(
        &mut self,
        project: &Path,
        id: &str,
        title: Option<&str>,
        role_spec: &str,
        bind: BTreeMap<String, String>,
        knowledge: BTreeMap<String, String>,
        model: Option<&str>,
    ) -> Result<()> {
        self.ensure_free_id(id, None)?;
        let (role_id, version) = super::role::parse_ref(role_spec)?;
        let role = super::role::Role::load_version(&project.join("roles"), role_id, version)?;
        for slot in bind.keys() {
            ensure!(
                role.inputs.contains_key(slot),
                "角色 {role_spec} 未声明输入槽位：{slot}"
            );
        }
        for slot in knowledge.keys() {
            ensure!(
                role.knowledge.contains_key(slot),
                "角色 {role_spec} 未声明知识槽位：{slot}"
            );
        }
        let mut reads = Vec::new();
        for slot in role.inputs.keys() {
            if let Some(src) = bind.get(slot)
                && !reads.iter().any(|r| r == src)
            {
                reads.push(src.clone());
            }
        }
        let mut files = Vec::new();
        for slot in role.knowledge.keys() {
            if let Some(file) = knowledge.get(slot)
                && !files.iter().any(|f| f == file)
            {
                files.push(file.clone());
            }
        }
        let agent = match model {
            Some(m) => {
                let mut a = self
                    .agent
                    .clone()
                    .unwrap_or(Agent {
                        executor: "auto".into(),
                        model: m.to_owned(),
                        effort: effort::default_for("auto", m).into(),
                        service_tier: service_tier::follow(),
                    });
                a.set_model(m);
                if !m.starts_with("local/") && a.executor == "pi" {
                    a.executor = "auto".into();
                }
                Some(a)
            }
            None => None,
        };
        let node = Node {
            id: id.to_owned(),
            title: title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&role.title)
                .to_owned(),
            kind: Kind::Agent,
            reads,
            files,
            writes: role.writes,
            gives: role.gives,
            pass: role.pass,
            end: None,
            commands: role.commands,
            run: Vec::new(),
            timeout_minutes: None,
            on_fail: None,
            each: None,
            agent,
            role: Some(role_spec.to_owned()),
            bind,
            knowledge,
        };
        self.nodes.push(node);
        self.bodies.insert(id.to_owned(), role.body);
        self.ensure_sound()
    }

    /// An ID for a new node: `base` or `base` with a number, taken by neither a
    /// node nor a body file in `dir`.
    pub fn free_id(&self, dir: &Path, base: &str) -> String {
        std::iter::once(base.to_owned())
            .chain((2..).map(|n| format!("{base}{n}")))
            .find(|id| {
                self.ensure_free_id(id, None).is_ok()
                    && !dir.join("nodes").join(format!("{id}.md")).exists()
            })
            .expect("numbers do not run out")
    }

    /// The agent a new node needs written on it: none while the workflow has a
    /// default, else another node's, else `DEFAULT_MODEL`. The service tier is
    /// that node's own choice and is not taken along.
    fn agent_for_new(&self) -> Option<Agent> {
        if self.agent.is_some() {
            return None;
        }
        self.nodes
            .iter()
            .find_map(|n| n.agent.clone())
            .map(|agent| Agent {
                service_tier: service_tier::follow(),
                ..agent
            })
            .or_else(|| {
                Some(Agent {
                    executor: default_executor(),
                    model: super::DEFAULT_MODEL.into(),
                    effort: effort::default_for("auto", super::DEFAULT_MODEL).into(),
                    service_tier: service_tier::follow(),
                })
            })
    }

    /// Adds a node of `kind` with default contents and returns its ID. A command
    /// node still needs its command chosen.
    pub fn add_default_node(&mut self, dir: &Path, kind: Kind) -> Result<String> {
        let (base, title, body) = match kind {
            Kind::Agent => (
                "agent",
                "新 Agent",
                "阅读本次需求并结合工程代码，完成这一步，给出清晰的结果。\n",
            ),
            Kind::Human => ("confirm", "人工确认", "核对材料后通过或打回。\n"),
            Kind::Command => ("command", "运行命令", "运行选定的命令。\n"),
        };
        let id = self.free_id(dir, base);
        let mut node = Node::new(&id, title, kind);
        if kind == Kind::Agent {
            node.agent = self.agent_for_new();
        }
        self.add_node(node, body.into())?;
        Ok(id)
    }

    /// Adds a node of the shared role `role_spec` (`<id>@<ver>`), its slots left
    /// to fill, and returns its ID.
    pub fn add_shared_node(&mut self, dir: &Path, project: &Path, role_spec: &str) -> Result<String> {
        let (role_id, _) = super::role::parse_ref(role_spec)?;
        let id = self.free_id(dir, role_id);
        let agent = self.agent_for_new();
        let (bind, knowledge) = Default::default();
        self.add_role_node(project, &id, None, role_spec, bind, knowledge, None)?;
        self.node_mut(&id)?.agent = agent;
        Ok(id)
    }

    /// Joins two nodes the way drawing a line from `from` to `to` means: `to`
    /// reads from `from`, filling its first empty required slot if it has a
    /// shared role. Drawn back to an upstream node, the line is `from`'s return
    /// edge to it. Roles are those found from `dir`.
    pub fn link(&mut self, dir: &Path, from: &str, to: &str) -> Result<Link> {
        ensure!(from != to, "节点不能连到自己");
        let (source, target) = (self.node(from)?, self.node(to)?);
        if self.upstream(source).contains(to) {
            if let Some(back) = &source.on_fail {
                ensure!(back.goto != to, "「{from}」已经有打回到「{to}」的失败回边");
                bail!(
                    "「{from}」到「{to}」连实线会成环；它已有打回到「{}」的失败回边，请选中那条修改",
                    back.goto
                );
            }
            self.set_on_fail(
                from,
                Some(OnFail {
                    goto: to.into(),
                    max: 2,
                    send: Vec::new(),
                    keep_best: None,
                }),
            )?;
            return Ok(Link::Return);
        }
        ensure!(
            !self.sources(target).contains(from),
            "「{from}」已经连到「{to}」，要改传递内容请选中这条连线"
        );
        let outputs = source.outputs();
        let output = match source.kind {
            Kind::Human => Some(CONSTRAINTS),
            _ => outputs.first().copied(),
        }
        .with_context(|| format!("「{from}」没有可传递的产出"))?;
        let name = format!("{from}.{output}");
        let slot = match (&target.role, super::role::find_roles_dir(dir)) {
            (Some(spec), Some(roles)) => {
                let (id, version) = super::role::parse_ref(spec)?;
                super::role::Role::load_version(&roles, id, version)?
                    .inputs
                    .into_iter()
                    .find(|(slot, def)| def.required && !target.bind.contains_key(slot))
                    .map(|(slot, _)| slot)
            }
            _ => None,
        };
        self.connect(&name, to, slot.as_deref())?;
        Ok(Link::Data)
    }

    /// Whether both hold the same definition, bodies included.
    pub fn same_as(&self, other: &Workflow) -> bool {
        self.bodies == other.bodies
            && serde_json::to_vec(self).ok() == serde_json::to_vec(other).ok()
    }

    /// Whether nodes may leave their model to the workflow.
    pub fn has_default_agent(&self) -> bool {
        self.agent.is_some()
    }

    pub fn default_agent(&self) -> Option<&Agent> {
        self.agent.as_ref()
    }

    /// What each node with a return edge depends on, itself included.
    fn returns_within(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.nodes
            .iter()
            .filter(|n| n.on_fail.is_some())
            .map(|n| {
                let upstream = self.upstream(n).into_iter().map(str::to_owned);
                (n.id.clone(), upstream.collect())
            })
            .collect()
    }

    /// Removes a node and cleans up dangling references in remaining nodes,
    /// return edges that lose their way back with it included.
    pub fn remove_node(&mut self, id: &str) -> Result<Removal> {
        ensure!(self.nodes.len() > 1, "工作流至少需要保留一个节点");
        let pos = self
            .nodes
            .iter()
            .position(|n| n.id == id)
            .with_context(|| format!("找不到节点 {id}"))?;
        let was_upstream = self.returns_within();
        self.nodes.remove(pos);
        self.bodies.remove(id);
        let prefix = format!("{id}.");
        let mut affected = Vec::new();
        let mut cleared_back_edges = Vec::new();
        for node in &mut self.nodes {
            let mut touched = false;
            let before_reads = node.reads.len();
            node.reads.retain(|r| !r.starts_with(&prefix));
            if node.reads.len() != before_reads {
                touched = true;
            }
            let before_bind = node.bind.len();
            node.bind.retain(|_, v| !v.starts_with(&prefix));
            if node.bind.len() != before_bind {
                touched = true;
            }
            if let Some(back) = &mut node.on_fail {
                if back.goto == id {
                    node.on_fail = None;
                    cleared_back_edges.push(node.id.clone());
                    touched = true;
                } else {
                    let before_send = back.send.len();
                    back.send.retain(|s| !s.starts_with(&prefix));
                    if back.send.len() != before_send {
                        touched = true;
                    }
                }
            }
            if touched {
                affected.push(node.id.clone());
            }
        }
        // Only what this removal cut off: the return edge itself, or single
        // outputs it sent back.
        for (name, upstream) in self.returns_within() {
            let lost = |other: &str| {
                was_upstream.get(&name).is_some_and(|w| w.contains(other))
                    && !upstream.contains(other)
            };
            let node = self.node_mut(&name)?;
            let Some(back) = &mut node.on_fail else {
                continue;
            };
            let sent = back.send.len();
            back.send
                .retain(|s| !split_ref(s).is_some_and(|(from, _)| lost(from)));
            let mut touched = back.send.len() != sent;
            if lost(&back.goto) {
                node.on_fail = None;
                cleared_back_edges.push(name.clone());
                touched = true;
            }
            if touched && !affected.contains(&name) {
                affected.push(name);
            }
        }
        // A loop that lost its list, its start or the way between goes, and
        // the current item with it.
        let broken: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| {
                n.each.as_ref().is_some_and(|each| {
                    each.list.starts_with(&prefix)
                        || !self.read_upstream(n).contains(each.goto.as_str())
                })
            })
            .map(|n| n.id.clone())
            .collect();
        for name in &broken {
            self.node_mut(name)?.each = None;
        }
        let outside: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.reads.iter().any(|r| r == ITEM) && self.each_of(&n.id).is_none())
            .map(|n| n.id.clone())
            .collect();
        let using: Vec<String> = outside
            .iter()
            .filter_map(|name| self.node(name).ok())
            .filter(|n| self.item_command(n).is_some())
            .map(|n| format!("「{}」", n.title))
            .collect();
        ensure!(
            using.is_empty(),
            "不能删除节点 {id}：删掉后逐项循环断开，这些步骤的命令还在用当前项（{{{ITEM}}}）：{}",
            using.join("、")
        );
        for name in &outside {
            self.node_mut(name)?.reads.retain(|r| r != ITEM);
        }
        for name in broken.into_iter().chain(outside) {
            if !affected.contains(&name) {
                affected.push(name);
            }
        }
        self.ensure_sound()?;
        Ok(Removal {
            affected,
            cleared_back_edges,
        })
    }

    /// The first command of `node` that takes the current item.
    fn item_command<'a>(&self, node: &'a Node) -> Option<&'a str> {
        node.run
            .iter()
            .chain(&node.commands)
            .find(|name| {
                self.commands.get(name.as_str()).is_some_and(|argv| {
                    argv.iter().flat_map(|a| placeholders(a)).any(|p| p == ITEM)
                })
            })
            .map(String::as_str)
    }

    /// Rewrites every output reference `map` gives a new name: reads, bindings,
    /// feedback and command placeholders.
    fn rewrite_refs(&mut self, map: impl Fn(&str) -> Option<String>) -> Result<()> {
        let apply = |name: &mut String| {
            if let Some(new) = map(name) {
                *name = new;
            }
        };
        for node in &mut self.nodes {
            node.reads.iter_mut().for_each(apply);
            node.bind.values_mut().for_each(apply);
            if let Some(back) = &mut node.on_fail {
                back.send.iter_mut().for_each(apply);
            }
            if let Some(each) = &mut node.each {
                apply(&mut each.list);
            }
        }
        for arg in self.commands.values_mut().flatten() {
            *arg = fill(arg, |name| {
                Ok(format!("{{{}}}", map(name).as_deref().unwrap_or(name)))
            })?;
        }
        Ok(())
    }

    /// Gives a node a new ID and follows it through every reference. Body text
    /// is left as written.
    pub fn rename_node(&mut self, old: &str, new: &str) -> Result<()> {
        self.node(old)?;
        self.ensure_free_id(new, Some(old))?;
        for node in &mut self.nodes {
            if node.id == old {
                node.id = new.into();
            }
            if let Some(back) = &mut node.on_fail
                && back.goto == old
            {
                back.goto = new.into();
            }
            if let Some(each) = &mut node.each
                && each.goto == old
            {
                each.goto = new.into();
            }
        }
        if let Some(body) = self.bodies.remove(old) {
            self.bodies.insert(new.into(), body);
        }
        self.rewrite_refs(|name| {
            split_ref(name)
                .filter(|(node, _)| *node == old)
                .map(|(_, output)| format!("{new}.{output}"))
        })?;
        self.ensure_sound()
    }

    /// Renames a declared output and everything that refers to it.
    pub fn rename_output(&mut self, id: &str, old: &str, new: &str) -> Result<()> {
        let node = self.node_mut(id)?;
        ensure!(node.role.is_none(), "节点 {id} 的产出来自共享角色，不能改名");
        ensure!(node.gives.contains_key(old), "节点 {id} 没有产出 {old}");
        if old == new {
            return Ok(());
        }
        node.ensure_free_output(new)?;
        if let Some(give) = node.gives.remove(old) {
            node.gives.insert(new.into(), give);
        }
        if let Some(keep) = node.on_fail.as_mut().and_then(|back| back.keep_best.as_mut())
            && keep.by == old
        {
            keep.by = new.into();
        }
        if let Some(value) = node.pass.remove(old) {
            node.pass.insert(new.into(), value);
        }
        if let Some(end) = &mut node.end {
            for name in [&mut end.when, &mut end.reason] {
                if name == old {
                    *name = new.into();
                }
            }
        }
        let (from, to) = (format!("{id}.{old}"), format!("{id}.{new}"));
        self.rewrite_refs(|name| (name == from).then(|| to.clone()))?;
        self.ensure_sound()
    }

    /// Gives a node one more text output, still to be described.
    pub fn add_output(&mut self, id: &str, name: &str) -> Result<()> {
        let node = self.node_mut(id)?;
        ensure!(node.role.is_none(), "节点 {id} 的产出来自共享角色，不能增加");
        node.ensure_free_output(name)?;
        node.gives.insert(name.into(), Give::Text(String::new()));
        self.ensure_sound()
    }

    /// Adds a copy of a node, reading what the original reads. A copy that
    /// returns to itself returns to the copy. The copy is in no loop, unless
    /// the node loops on its own: two loops may not share steps.
    pub fn copy_node(&mut self, id: &str, new: &str) -> Result<()> {
        let mut node = self.node(id)?.clone();
        self.ensure_free_id(new, None)?;
        let body = self.instructions(&node)?;
        node.id = new.into();
        if let Some(back) = &mut node.on_fail {
            if back.goto == id {
                back.goto = new.into();
            }
            for name in &mut back.send {
                if let Some((from, output)) = split_ref(name)
                    && from == id
                {
                    *name = format!("{new}.{output}");
                }
            }
        }
        // Nor may it send the run back into one from outside.
        if node
            .on_fail
            .as_ref()
            .is_some_and(|back| back.goto != new && self.each_of(&back.goto).is_some())
        {
            node.on_fail = None;
        }
        match &mut node.each {
            Some(each) if each.goto == id => each.goto = new.into(),
            _ => {
                if let Some(command) = self.item_command(&node) {
                    bail!(
                        "不能复制节点 {id}：复制件在循环外，读不到当前项，而它的命令 {command} 在用 {{{ITEM}}}"
                    );
                }
                node.each = None;
                node.reads.retain(|r| r != ITEM);
            }
        }
        // A command that writes the node's own outputs names the node, so the
        // copy takes a copy of it.
        fn output_of<'a>(node: &str, name: &'a str) -> Option<&'a str> {
            let (from, output) = split_ref(name)?;
            (from == node).then_some(output)
        }
        for command in &mut node.run {
            let Some(argv) = self.commands.get(command.as_str()) else {
                continue;
            };
            if !argv.iter().flat_map(|a| placeholders(a)).any(|p| output_of(id, p).is_some()) {
                continue;
            }
            let argv = argv
                .iter()
                .map(|arg| {
                    fill(arg, |name| {
                        Ok(output_of(id, name)
                            .map_or_else(|| format!("{{{name}}}"), |out| format!("{{{new}.{out}}}")))
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let mut copy = format!("{command}-{new}");
            while self.commands.contains_key(&copy) {
                copy.push('-');
            }
            self.commands.insert(copy.clone(), argv);
            *command = copy;
        }
        self.nodes.push(node);
        self.bodies.insert(new.into(), body);
        self.ensure_sound()
    }

    /// Detaches a shared role reference so the node becomes an inline node whose
    /// prompt and contract can be freely edited within this workflow only.
    pub fn detach_role(&mut self, id: &str) -> Result<()> {
        let node = self
            .nodes
            .iter_mut()
            .find(|n| n.id == id)
            .with_context(|| format!("找不到节点 {id}"))?;
        ensure!(node.role.is_some(), "节点 {id} 本身已经是独立节点");
        node.role = None;
        node.bind.clear();
        node.knowledge.clear();
        self.ensure_sound()
    }

    /// Freely edits node metadata, prompt body, model, permissions and outputs.
    pub fn edit_node_full(&mut self, id: &str, edit: NodeEdit) -> Result<()> {
        if edit.default_agent {
            self.node_mut(id)?.agent = None;
        }
        if edit.model.is_some() || edit.effort.is_some() {
            self.edit_node(id, None, edit.model.as_deref(), edit.effort.as_deref())?;
        }
        if let Some(body) = edit.body {
            self.edit_node(id, Some(body), None, None)?;
        }
        let node = self
            .nodes
            .iter_mut()
            .find(|n| n.id == id)
            .with_context(|| format!("找不到节点 {id}"))?;
        if let Some(title) = edit.title {
            ensure!(!title.trim().is_empty(), "节点标题不能为空");
            node.title = title;
        }
        if let Some(writes) = edit.writes {
            node.writes = writes;
        }
        if let Some(gives) = edit.gives {
            node.gives = gives;
        }
        if let Some(pass) = edit.pass {
            node.pass = pass;
        }
        if let Some(commands) = edit.commands {
            node.commands = commands;
        }
        if let Some(run) = edit.run {
            node.run = run;
        }
        if let Some(reads) = edit.reads {
            node.reads = reads;
        }
        if let Some(files) = edit.files {
            node.files = files;
        }
        if let Some(timeout) = edit.timeout_minutes {
            node.timeout_minutes = timeout;
        }
        if let Some(bind) = edit.bind {
            let old = std::mem::replace(&mut node.bind, bind);
            follow_slots(&mut node.reads, &old, &node.bind);
        }
        if let Some(knowledge) = edit.knowledge {
            let old = std::mem::replace(&mut node.knowledge, knowledge);
            follow_slots(&mut node.files, &old, &node.knowledge);
        }
        self.ensure_sound()
    }

    /// Connects an upstream output (`run.requirement` or `<node>.<out>`) to `to_node`.
    /// When `slot` is given, updates `to_node.bind[slot]` and syncs `reads`.
    pub fn connect(
        &mut self,
        from_output: &str,
        to_node: &str,
        slot: Option<&str>,
    ) -> Result<()> {
        ensure!(self.resolves(from_output), "找不到上游产出 {from_output}");
        let node = self
            .nodes
            .iter_mut()
            .find(|n| n.id == to_node)
            .with_context(|| format!("找不到目标节点 {to_node}"))?;
        if let Some(slot_name) = slot {
            ensure!(
                node.role.is_some(),
                "节点 {to_node} 未引用共享角色，不需要指定 --slot"
            );
            if let Some(old_src) = node.bind.insert(slot_name.to_owned(), from_output.to_owned())
                && old_src != from_output
                && !node.bind.values().any(|v| v == &old_src)
            {
                node.reads.retain(|r| r != &old_src);
            }
        }
        if !node.reads.iter().any(|r| r == from_output) {
            node.reads.push(from_output.to_owned());
        }
        self.ensure_sound()
    }

    /// Disconnects either a specific `<from_node>.<item>` or all edges from `from_node` to `to_node`.
    pub fn disconnect(
        &mut self,
        from_node: &str,
        to_node: &str,
        item: Option<&str>,
    ) -> Result<()> {
        let node = self
            .nodes
            .iter_mut()
            .find(|n| n.id == to_node)
            .with_context(|| format!("找不到目标节点 {to_node}"))?;
        let target = item.map(|out| format!("{from_node}.{out}"));
        let prefix = format!("{from_node}.");
        let matches = |r: &str| match &target {
            Some(exact) => r == exact,
            None => r.starts_with(&prefix),
        };
        let before = node.reads.len();
        node.reads.retain(|r| !matches(r));
        node.bind.retain(|_, v| !matches(v));
        let unchanged = node.reads.len() == before;
        if unchanged {
            let target = self.node(to_node)?;
            ensure!(
                !(target.reads.iter().any(|r| r == ITEM)
                    && self.list_node(to_node) == Some(from_node)),
                "这条线来自逐项清单，要去掉先改 each"
            );
        }
        let node = self.node_mut(to_node)?;
        ensure!(
            node.reads.len() < before,
            "节点 {to_node} 没有读取来自 {from_node} 的对应产出"
        );
        self.ensure_sound()
    }

    /// Sets, replaces, or clears the dashed `on_fail` return edge on `from_node`.
    pub fn set_on_fail(&mut self, from_node: &str, on_fail: Option<OnFail>) -> Result<()> {
        let node = self
            .nodes
            .iter_mut()
            .find(|n| n.id == from_node)
            .with_context(|| format!("找不到节点 {from_node}"))?;
        node.on_fail = on_fail;
        self.ensure_sound()
    }

    /// Edit the source only: the Codex service tier of one node.
    pub fn set_service_tier(&mut self, id: &str, tier: &str) -> Result<()> {
        let node = self.node(id)?;
        ensure!(node.kind == Kind::Agent, "只有 agent 节点可以设置服务档");
        let mut agent = self.agent(node)?.clone();
        service_tier::check(&agent.executor, &agent.model, tier)?;
        agent.service_tier = tier.into();
        self.nodes.iter_mut().find(|n| n.id == id).unwrap().agent = Some(agent);
        self.ensure_sound()
    }

    /// Edit the source only. A new model keeps the saved effort, which
    /// `flow check` reports if the model does not take it.
    pub fn edit_node(
        &mut self,
        id: &str,
        body: Option<String>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<()> {
        let node = self.node(id)?;
        if let Some(model) = model {
            ensure!(node.kind == Kind::Agent, "只有 agent 节点可以更换模型");
            let (provider, name) = model.split_once('/').context("需要 提供方/模型")?;
            let provider = crate::runtime::provider(provider)?;
            ensure!(
                !name.is_empty()
                    && !name.contains(['/', ':'])
                    && !name.chars().any(char::is_whitespace),
                "模型 ID 无效"
            );
            if provider == crate::auth::Provider::Gemini {
                crate::runtime::validate_gemini(name)?;
            }
            let mut agent = self.agent(node)?.clone();
            agent.set_model(model);
            self.nodes.iter_mut().find(|n| n.id == id).unwrap().agent = Some(agent);
        }
        if let Some(effort) = effort {
            let node = self.node(id)?;
            ensure!(node.kind == Kind::Agent, "只有 agent 节点可以调节强度");
            let mut agent = self.agent(node)?.clone();
            effort::check(&agent.executor, &agent.model, effort)?;
            agent.effort = effort.into();
            self.nodes.iter_mut().find(|n| n.id == id).unwrap().agent = Some(agent);
        }
        if let Some(text) = body {
            ensure!(
                self.node(id)?.role.is_none(),
                "节点 {id} 引用了共享角色，不能从单条工作流直接覆盖公共角色正文；请修改角色并升级版本"
            );
            self.bodies.insert(id.into(), text);
        }
        Ok(())
    }

    pub(super) fn for_trial(
        name: &str,
        node: Node,
        body: String,
        agent: Agent,
        commands: BTreeMap<String, Vec<String>>,
        env: BTreeMap<String, String>,
    ) -> Self {
        let mut bodies = BTreeMap::new();
        bodies.insert(node.id.clone(), body);
        Self {
            format: 1,
            name: name.to_owned(),
            agent: Some(agent),
            env,
            commands,
            requires: Vec::new(),
            replan: false,
            nodes: vec![node],
            bodies,
        }
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let _guard = definition_lock(false)?;
        Self::read_bundle(dir)
    }

    fn read_bundle(dir: &Path) -> Result<Self> {
        // If a writer was interrupted, the old manifest and every overwritten
        // file remain together. Unchanged files are still in the original tree.
        let previous = files::target(dir, PREVIOUS)?;
        let interrupted = previous.try_exists()?;
        let file = files::target(if interrupted { &previous } else { dir }, "workflow.json")?;
        let text =
            fs::read_to_string(&file).with_context(|| format!("无法读取 {}", file.display()))?;
        let mut workflow: Self =
            serde_json::from_str(&text).with_context(|| format!("{} 格式有误", file.display()))?;
        for node in &workflow.nodes {
            if valid_id(&node.id) {
                let name = format!("nodes/{}.md", node.id);
                let source = if interrupted && previous.join(&name).try_exists()? {
                    &previous
                } else {
                    dir
                };
                if let Ok(path) = files::target(source, &name)
                    && let Ok(text) = fs::read_to_string(&path)
                {
                    workflow.bodies.insert(node.id.clone(), text);
                }
            }
        }
        workflow.resolve_roles(dir)?;
        workflow.validate()?;
        Ok(workflow)
    }

    pub(super) fn resolve_roles(&mut self, dir: &Path) -> Result<()> {
        let roles_dir = super::role::find_roles_dir(dir);
        for node in &mut self.nodes {
            let Some(spec) = node.role.clone() else {
                ensure!(
                    node.bind.is_empty() && node.knowledge.is_empty(),
                    "节点 {} 未使用 role 时不能声明 bind 或 knowledge",
                    node.id
                );
                continue;
            };
            ensure!(
                node.kind == Kind::Agent,
                "节点 {}：只有 Agent 节点可以引用共享角色",
                node.id
            );
            let (role_id, version) = super::role::parse_ref(&spec)?;
            let Some(roles_dir) = &roles_dir else {
                // Frozen run snapshots under runs/<id>/workflow/ already store
                // the resolved body, reads, files and outputs.
                if self.bodies.contains_key(&node.id) && !node.gives.is_empty() {
                    continue;
                }
                bail!(
                    "节点 {} 引用了角色 {}@{}，但找不到 roles/ 目录",
                    node.id,
                    role_id,
                    version
                );
            };
            let role = super::role::Role::load_version(roles_dir, role_id, version)?;
            for (slot, def) in &role.inputs {
                if def.required && !node.bind.contains_key(slot) {
                    bail!(
                        "节点 {} 引用角色 {}@{} 缺少必填输入绑定：{slot}（{}）",
                        node.id,
                        role_id,
                        version,
                        def.about
                    );
                }
            }
            for slot in node.bind.keys() {
                ensure!(
                    role.inputs.contains_key(slot),
                    "节点 {} 绑定了角色 {}@{} 未声明的输入槽位：{slot}",
                    node.id,
                    role_id,
                    version
                );
            }
            for (slot, def) in &role.knowledge {
                if def.required && !node.knowledge.contains_key(slot) {
                    bail!(
                        "节点 {} 引用角色 {}@{} 缺少必填知识绑定：{slot}（{}）",
                        node.id,
                        role_id,
                        version,
                        def.about
                    );
                }
            }
            for slot in node.knowledge.keys() {
                ensure!(
                    role.knowledge.contains_key(slot),
                    "节点 {} 绑定了角色 {}@{} 未声明的知识槽位：{slot}",
                    node.id,
                    role_id,
                    version
                );
            }
            self.bodies.insert(node.id.clone(), role.body);
            for slot in role.inputs.keys() {
                if let Some(source) = node.bind.get(slot)
                    && !node.reads.iter().any(|r| r == source)
                {
                    node.reads.push(source.clone());
                }
            }
            for slot in role.knowledge.keys() {
                if let Some(file) = node.knowledge.get(slot)
                    && !node.files.iter().any(|f| f == file)
                {
                    node.files.push(file.clone());
                }
            }
            if node.gives.is_empty() {
                node.gives = role.gives;
            }
            if node.pass.is_empty() {
                node.pass = role.pass;
            }
            if !node.writes && role.writes {
                node.writes = true;
            }
            if node.commands.is_empty() && !role.commands.is_empty() {
                node.commands = role.commands;
            }
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<()> {
        let (mut found, cycle) = self.problems();
        // A missing read breaks the order too, so a cycle is named on its own.
        if found.is_empty() {
            found.extend(cycle);
        }
        refuse(found)
    }

    pub fn view(&self) -> WorkflowView {
        let mut edges = Vec::new();
        for node in &self.nodes {
            for source in self.sources(node) {
                let mut items = Vec::new();
                for name in &node.reads {
                    if let Some((from, output)) = split_ref(name)
                        && from == source
                        && !items.iter().any(|existing| existing == output)
                    {
                        items.push(output.to_owned());
                    }
                }
                if node.reads.iter().any(|r| r == ITEM)
                    && let Some((end, _)) = self.each_of(&node.id)
                    && let Some((from, output)) =
                        end.each.as_ref().and_then(|each| split_ref(&each.list))
                    && from == source
                    && !items.iter().any(|existing| existing == output)
                {
                    items.push(output.to_owned());
                }
                edges.push(Edge {
                    from: source.into(),
                    to: node.id.clone(),
                    back: false,
                    items,
                });
            }
            if let Some(back) = &node.on_fail {
                edges.push(Edge {
                    from: node.id.clone(),
                    to: back.goto.clone(),
                    back: true,
                    items: back.send.clone(),
                });
            }
        }
        let mut workflow = self.clone();
        let bodies = std::mem::take(&mut workflow.bodies);
        WorkflowView {
            workflow,
            bodies,
            edges,
            layout: Layout::new(),
        }
    }

    pub fn save_in_project(&self, project: &Path) -> Result<PathBuf> {
        self.write_project(project, false)
    }

    pub(super) fn write_project(&self, project: &Path, create: bool) -> Result<PathBuf> {
        self.validate()?;
        ensure!(!self.name.contains('/'), "工作流名称只能是单个目录名");
        let root = files::target(project, "workflows")?;
        fs::create_dir_all(&root)?;
        let dir = files::target(&root, &self.name)?;
        self.publish(&dir, None, create)?;
        Ok(dir)
    }

    /// Stage a complete bundle on the destination volume before publishing it.
    pub fn save(&self, dir: &Path) -> Result<()> {
        self.save_checked(dir, None)
    }

    pub fn save_checked(&self, dir: &Path, original: Option<&Workflow>) -> Result<()> {
        self.publish(dir, original, false)
    }

    /// Everything that keeps this definition from being saved to `dir`.
    pub fn issues(&self, dir: &Path) -> Vec<Issue> {
        let (mut found, cycle) = self.problems();
        found.extend(cycle);
        found.extend(self.role_issues(dir));
        found
    }

    /// Slots of shared roles left unfilled or unknown, for the roles found from
    /// `from`.
    pub fn role_issues(&self, from: &Path) -> Vec<Issue> {
        let Some(roles_dir) = super::role::find_roles_dir(from) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for node in &self.nodes {
            let Some(spec) = &node.role else {
                continue;
            };
            let mut report = |part: Part, message: String| {
                found.push(Issue {
                    node: Some(node.id.clone()),
                    message,
                    part,
                    structural: false,
                });
            };
            let role = match super::role::parse_ref(spec).and_then(|(id, version)| {
                super::role::Role::load_version(&roles_dir, id, version)
            }) {
                Ok(role) => role,
                Err(e) => {
                    report(Part::Node, format!("{e:#}"));
                    continue;
                }
            };
            for (slot, def) in &role.inputs {
                if def.required && !node.bind.contains_key(slot) {
                    report(Part::Bind(slot.clone()), format!(
                        "节点 {} 引用角色 {spec} 缺少必填输入绑定：{slot}（{}）",
                        node.id, def.about
                    ));
                }
            }
            for slot in node.bind.keys() {
                if !role.inputs.contains_key(slot) {
                    report(Part::Bind(slot.clone()), format!(
                        "节点 {} 绑定了角色 {spec} 未声明的输入槽位：{slot}",
                        node.id
                    ));
                }
            }
            for (slot, def) in &role.knowledge {
                if def.required && !node.knowledge.contains_key(slot) {
                    report(Part::Knowledge(slot.clone()), format!(
                        "节点 {} 引用角色 {spec} 缺少必填知识绑定：{slot}（{}）",
                        node.id, def.about
                    ));
                }
            }
            for slot in node.knowledge.keys() {
                if !role.knowledge.contains_key(slot) {
                    report(Part::Knowledge(slot.clone()), format!(
                        "节点 {} 绑定了角色 {spec} 未声明的知识槽位：{slot}",
                        node.id
                    ));
                }
            }
        }
        found
    }

    /// A node new to this save must not take over a body file already in the
    /// folder: that one is the user's.
    fn keep_foreign_bodies(&self, dir: &Path, original: Option<&Workflow>) -> Result<()> {
        // Without an original, what the manifest on disk names is the
        // definition being replaced, even one that no longer loads.
        let known: Vec<String> = match original {
            Some(before) => before.nodes.iter().map(|n| n.id.clone()).collect(),
            None => fs::read(dir.join("workflow.json"))
                .ok()
                .and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok())
                .iter()
                .flat_map(|manifest| manifest["nodes"].as_array().into_iter().flatten())
                .filter_map(|node| node["id"].as_str().map(str::to_owned))
                .collect(),
        };
        for node in &self.nodes {
            if known.iter().any(|id| id.eq_ignore_ascii_case(&node.id)) {
                continue;
            }
            let file = dir.join("nodes").join(format!("{}.md", node.id));
            ensure!(
                !file.try_exists()?,
                "{} 已经存在且不属于这个工作流，请换一个节点 ID 或先移走这个文件",
                file.display()
            );
        }
        Ok(())
    }

    fn publish(&self, dir: &Path, original: Option<&Workflow>, create: bool) -> Result<()> {
        self.validate()?;
        let dir = std::path::absolute(dir)?;
        if let Some(issue) = self.role_issues(&dir).first() {
            bail!("{}", issue.message);
        }
        let parent = dir.parent().context("缺少工作流父目录")?;
        fs::create_dir_all(parent)?;
        let stage = tempfile::tempdir_in(parent)?;
        let nodes = stage.path().join("nodes");
        fs::create_dir(&nodes)?;
        let mut names = Vec::new();
        for node in &self.nodes {
            let name = format!("nodes/{}.md", node.id);
            fs::write(
                files::target(stage.path(), &name)?,
                self.instructions(node)?,
            )?;
            names.push(name);
        }
        fs::write(
            stage.path().join("workflow.json"),
            format!("{}\n", serde_json::to_string_pretty(self)?),
        )?;
        names.push("workflow.json".to_owned());
        let _guard = definition_lock(true)?;
        ensure!(
            !create || !dir.try_exists()?,
            "同名工作流目录已存在，请改名后重新提案"
        );
        if let Some(expected) = original {
            let current = Self::read_bundle(&dir)?;
            ensure!(current.same_as(expected), "工作流已在别处修改，请刷新后重试");
        }
        self.keep_foreign_bodies(&dir, original)?;
        if !dir.try_exists()? {
            fs::rename(stage.path(), dir)?;
            return Ok(());
        }
        // Replace only managed files. Shared workflows may contain other files
        // and even a Git repository. Keep originals for rollback, publish JSON last.
        let nodes = files::target(&dir, "nodes")?;
        fs::create_dir_all(&nodes)?;
        let previous = files::target(&dir, PREVIOUS)?;
        ensure!(
            !previous.try_exists()?,
            "上次保存中断，旧文件保存在 {}",
            previous.display()
        );
        let backup = tempfile::tempdir_in(parent)?;
        let originals = backup.path().join("originals");
        fs::create_dir_all(originals.join("nodes"))?;
        let mut changes = Vec::new();
        for name in names {
            let file = files::target(&dir, &name)?;
            let exists = file.try_exists()?;
            if exists {
                ensure!(file.is_file(), "{} 不是普通文件", file.display());
                fs::copy(&file, originals.join(&name))?;
            }
            changes.push((name, file, exists));
        }
        // An atomic rename switches Weft readers to the old snapshot until
        // every replacement has succeeded. This also covers process termination.
        fs::rename(&originals, &previous)?;
        let mut applied = 0;
        let publish = (|| -> Result<()> {
            for (name, file, _) in &changes {
                fs::rename(stage.path().join(name), file)?;
                applied += 1;
            }
            fs::rename(&previous, &originals)?;
            Ok(())
        })();
        if let Err(error) = publish {
            for (name, file, existed) in changes[..applied].iter().rev() {
                if *existed {
                    let copy = stage.path().join(name);
                    fs::copy(previous.join(name), &copy)?;
                    fs::rename(copy, file)?;
                } else {
                    fs::remove_file(file)?;
                }
            }
            fs::rename(&previous, &originals)?;
            return Err(error);
        }
        // Only the body files of nodes this save removed or renamed: anything
        // else in the folder is the user's. The new manifest is already in
        // place and names none of them, so one left behind does no harm.
        for node in original.iter().flat_map(|w| &w.nodes) {
            if !self
                .nodes
                .iter()
                .any(|n| n.id.eq_ignore_ascii_case(&node.id))
                && let Ok(file) = files::target(&dir, &format!("nodes/{}.md", node.id))
            {
                let _ = fs::remove_file(file);
            }
        }
        Ok(())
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
        self.bodies
            .get(&node.id)
            .cloned()
            .with_context(|| format!("无法读取 nodes/{}.md", node.id))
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

    /// Nodes this one reads from directly. Reading the current item is reading
    /// from the node that lists the items.
    pub fn sources<'a>(&'a self, node: &'a Node) -> BTreeSet<&'a str> {
        let mut found = read_sources(node);
        if node.reads.iter().any(|r| r == ITEM) {
            found.extend(self.list_node(&node.id));
        }
        found
    }

    /// The node and everything it depends on.
    pub fn upstream<'a>(&'a self, node: &'a Node) -> BTreeSet<&'a str> {
        self.closure(node, |n| self.sources(n))
    }

    /// `upstream` by the lines between nodes alone, which is what loops are
    /// made of.
    fn read_upstream<'a>(&'a self, node: &'a Node) -> BTreeSet<&'a str> {
        self.closure(node, read_sources)
    }

    fn closure<'a>(
        &'a self,
        node: &'a Node,
        sources: impl Fn(&'a Node) -> BTreeSet<&'a str>,
    ) -> BTreeSet<&'a str> {
        let mut found = BTreeSet::from([node.id.as_str()]);
        let mut pending = vec![node];
        while let Some(next) = pending.pop() {
            for id in sources(next) {
                if found.insert(id) {
                    pending.extend(self.nodes.iter().find(|n| n.id == id));
                }
            }
        }
        found
    }

    /// The steps of the loop `end` ends: those after its start and before it,
    /// both included. Empty if it ends none.
    pub fn loop_body<'a>(&'a self, end: &'a Node) -> BTreeSet<&'a str> {
        let Some(each) = &end.each else {
            return BTreeSet::new();
        };
        self.read_upstream(end)
            .into_iter()
            .filter(|id| {
                self.nodes
                    .iter()
                    .any(|n| n.id == *id && self.read_upstream(n).contains(each.goto.as_str()))
            })
            .collect()
    }

    /// The loop `id` is in: the node that ends it and its steps.
    pub fn each_of<'a>(&'a self, id: &str) -> Option<(&'a Node, BTreeSet<&'a str>)> {
        self.nodes
            .iter()
            .filter(|n| n.each.is_some())
            .map(|end| (end, self.loop_body(end)))
            .find(|(_, body)| body.contains(id))
    }

    /// The node that lists the items of the loop `id` is in.
    fn list_node(&self, id: &str) -> Option<&str> {
        let (end, _) = self.each_of(id)?;
        split_ref(&end.each.as_ref()?.list).map(|(node, _)| node)
    }

    /// What a loop depends on from outside it, the list included. Redoing any
    /// of these starts the list over.
    pub fn loop_sources<'a>(&'a self, end: &'a Node) -> BTreeSet<&'a str> {
        let body = self.loop_body(end);
        let mut found: BTreeSet<&str> = self
            .nodes
            .iter()
            .filter(|n| body.contains(n.id.as_str()))
            .flat_map(|n| self.sources(n))
            .collect();
        found.extend(
            end.each
                .as_ref()
                .and_then(|each| split_ref(&each.list))
                .map(|(node, _)| node),
        );
        found.retain(|id| !body.contains(id));
        found
    }

    /// Execution order: every node after the ones it reads from, otherwise in
    /// the order written. The steps of a loop run together, once everything it
    /// depends on from outside is done. Nodes on a cycle are left out; a read of
    /// a node that is not there does not count as one.
    pub fn order(&self) -> Vec<&Node> {
        let mut loops: Vec<_> = self
            .nodes
            .iter()
            .filter(|n| n.each.is_some())
            .map(|end| (self.loop_body(end), self.loop_sources(end)))
            .collect();
        // Loops that share steps are refused; they keep the plain order here.
        let mut seen = BTreeSet::new();
        if !loops.iter().flat_map(|(body, _)| body).all(|id| seen.insert(*id)) {
            loops.clear();
        }
        let mut order: Vec<&Node> = Vec::new();
        let mut open: Option<usize> = None;
        loop {
            let done = |id: &str| {
                order.iter().any(|done| done.id == id) || !self.nodes.iter().any(|n| n.id == id)
            };
            let next = self.nodes.iter().find(|n| {
                let in_loop = loops.iter().position(|(body, _)| body.contains(n.id.as_str()));
                !order.iter().any(|o| o.id == n.id)
                    && self.sources(n).iter().all(|id| done(id))
                    && match open {
                        Some(open) => in_loop == Some(open),
                        None => in_loop.is_none_or(|i| loops[i].1.iter().all(|id| done(id))),
                    }
            });
            let Some(next) = next else {
                return order;
            };
            order.push(next);
            open = loops
                .iter()
                .position(|(body, _)| body.contains(next.id.as_str()))
                .filter(|&i| {
                    loops[i].0.iter().any(|id| !order.iter().any(|o| o.id == *id))
                });
        }
    }

    fn resolves(&self, name: &str) -> bool {
        name == REQUIREMENT
            || split_ref(name).is_some_and(|(id, output)| {
                self.nodes
                    .iter()
                    .any(|n| n.id == id && n.outputs().contains(&output))
            })
    }

    /// Fails if the graph itself is broken, whatever is still to be filled in.
    fn ensure_sound(&self) -> Result<()> {
        let (mut found, cycle) = self.problems();
        found.extend(cycle);
        found.retain(|issue| issue.structural);
        refuse(found)
    }

    /// The problems of the definition alone, and apart from them the dependency
    /// cycle if it has one.
    fn problems(&self) -> (Vec<Issue>, Option<Issue>) {
        let issue = |node: Option<&Node>, part, structural, message| Issue {
            node: node.map(|n| n.id.clone()),
            message,
            part,
            structural,
        };
        let mut found = Vec::new();
        if self.format != 1 {
            let message = format!("不支持格式版本 {}", self.format);
            found.push(issue(None, Part::Node, false, message));
        }
        if self.name.trim().is_empty() {
            found.push(issue(None, Part::Node, false, "工作流名称不能为空".into()));
        }
        if self.nodes.is_empty() {
            found.push(issue(None, Part::Node, true, "没有节点".into()));
        }
        if self.replan && self.agent.is_none() {
            let message = "打开了自主改计划（replan），需要默认 agent".into();
            found.push(issue(None, Part::Model, false, message));
        }
        for (name, argv) in &self.commands {
            if argv.is_empty() {
                found.push(issue(None, Part::Command(name.clone()), false, format!("命令 {name} 为空")));
            }
        }
        for (name, value) in &self.env {
            if placeholders(value).any(|p| p != CACHE) {
                let message = format!("环境变量 {name} 只能引用 {{cache}}");
                found.push(issue(None, Part::Node, false, message));
            }
        }
        for r in &self.requires {
            if r.run.is_empty() {
                let message = format!("前置条件“{}”没有检查命令", r.name);
                found.push(issue(None, Part::Node, false, message));
            }
        }
        let mut seen = BTreeSet::new();
        for node in &self.nodes {
            if !seen.insert(node.id.to_ascii_lowercase()) {
                let message = format!("节点 {} 重复", node.id);
                found.push(issue(Some(node), Part::Node, true, message));
            }
            let (mut broken, mut missing) = (Vec::new(), Vec::new());
            self.node_problems(node, |part, text| broken.push((part, text)), |part, text| {
                missing.push((part, text))
            });
            for (structural, texts) in [(true, broken), (false, missing)] {
                for (part, text) in texts {
                    let message = format!("节点 {}：{text}", node.id);
                    found.push(issue(Some(node), part, structural, message));
                }
            }
        }
        self.each_problems(|node, part, structural, text| {
            let message = format!("节点 {}：{text}", node.id);
            found.push(issue(Some(node), part, structural, message));
        });
        let order = self.order();
        let looped: Vec<_> = self
            .nodes
            .iter()
            .filter(|n| !order.iter().any(|o| o.id == n.id))
            .map(|n| n.id.as_str())
            .collect();
        let cycle = (!looped.is_empty()).then(|| {
            let message = format!("这些节点互相依赖：{}", looped.join("、"));
            issue(None, Part::Node, true, message)
        });
        (found, cycle)
    }

    /// What is wrong with the loops over lists. `report` also takes whether the
    /// graph itself is broken.
    fn each_problems<'a>(&'a self, mut report: impl FnMut(&'a Node, Part, bool, String)) {
        let loops: Vec<_> = self
            .nodes
            .iter()
            .filter(|n| n.each.is_some())
            .map(|end| (end, self.loop_body(end)))
            .collect();
        for (index, (end, body)) in loops.iter().enumerate() {
            let Some(each) = &end.each else { continue };
            if !self.read_upstream(end).contains(each.goto.as_str()) {
                let text = format!("each 只能从它自己或上游节点开始，不能从 {}", each.goto);
                report(end, Part::Node, true, text);
                continue;
            }
            let list = split_ref(&each.list).and_then(|(id, output)| {
                let node = self.nodes.iter().find(|n| n.id == id)?;
                matches!(node.gives.get(output), Some(Give::Items { .. })).then_some(node)
            });
            match list {
                None => {
                    let text = format!("each 的 list 要是清单类产出，{} 不是", each.list);
                    report(end, Part::Node, false, text);
                }
                Some(list) if self.upstream(list).iter().any(|id| body.contains(id)) => {
                    let text = format!("清单 {} 不能来自循环体或依赖循环体", each.list);
                    report(end, Part::Node, false, text);
                }
                Some(_) => {}
            }
            if let Ok(start) = self.node(&each.goto)
                && !start.reads.iter().any(|r| r == ITEM)
            {
                let text = format!("循环从 {} 开始，它要读 {ITEM}", each.goto);
                report(end, Part::Reads, false, text);
            }
            for (other, shared) in &loops[..index] {
                if !body.is_disjoint(shared) {
                    let text = format!(
                        "逐项循环和节点 {} 的重叠了：循环不能嵌套或交叉",
                        other.id
                    );
                    report(end, Part::Node, true, text);
                }
            }
        }
        let inside = |id: &str| loops.iter().position(|(_, body)| body.contains(id));
        for node in &self.nodes {
            let own = inside(&node.id);
            if own.is_none() && node.reads.iter().any(|r| r == ITEM) {
                let text = format!("读了 {ITEM}，但只有逐项循环体里的步骤能读");
                report(node, Part::Reads, false, text);
            }
            let Some(back) = &node.on_fail else { continue };
            let target = inside(&back.goto);
            if own.is_some() && target != own {
                let text = format!("在逐项循环里，不能打回到循环外的 {}", back.goto);
                report(node, Part::Return, true, text);
            } else if own.is_none() && target.is_some() {
                let text = format!("在逐项循环外，不能打回到循环里的 {}", back.goto);
                report(node, Part::Return, true, text);
            }
        }
    }

    /// `broken` takes what is wrong with the graph, `report` what is missing.
    fn node_problems(
        &self,
        node: &Node,
        mut broken: impl FnMut(Part, String),
        mut report: impl FnMut(Part, String),
    ) {
        if !valid_id(&node.id) || node.id == "run" {
            broken(Part::Node, "名字只能用字母、数字、- 和 _，且不能叫 run".into());
        }
        if let Err(e) = self.instructions(node) {
            report(Part::Body, format!("{e:#}"));
        }
        for name in &node.reads {
            if name != ITEM && !self.resolves(name) {
                report(Part::Reads, format!("读取的 {name} 不存在"));
            }
        }
        for name in node.commands.iter().chain(&node.run) {
            let Some(argv) = self.commands.get(name) else {
                report(Part::Commands, format!("命令 {name} 没有定义"));
                continue;
            };
            for used in argv.iter().flat_map(|a| placeholders(a)) {
                if used == CACHE {
                    continue;
                }
                // Where a command is to write what its node hands over.
                if node.kind == Kind::Command
                    && split_ref(used)
                        .is_some_and(|(id, out)| id == node.id && node.gives.contains_key(out))
                {
                    continue;
                }
                if node.kind == Kind::Agent {
                    report(Part::Commands, format!("命令 {name} 引用了 {used}，不能授权给 agent"));
                } else if !node.reads.iter().any(|r| r == used) {
                    report(Part::Reads, format!("命令 {name} 引用了 {used}，需要写进 reads"));
                }
            }
        }
        match node.kind {
            Kind::Agent => {
                match self.agent(node) {
                    Ok(agent) => {
                        if !crate::runtime::executor::ExecutorKind::parse_supported(&agent.executor)
                        {
                            report(Part::Model, format!("不支持执行器 {}", agent.executor));
                        } else if let Err(err) =
                            crate::runtime::executor::resolve(&agent.executor, &agent.model)
                        {
                            // Keep model_problems messaging consistent when provider/model syntax is malformed.
                            if agent.model.contains('/') {
                                report(Part::Model, format!("{err:#}"));
                            }
                        }
                        for problem in model_problems(&agent.model, &agent.effort) {
                            report(Part::Model, problem);
                        }
                        if let Err(err) = service_tier::check_known(&agent.service_tier) {
                            report(Part::Model, format!("{err:#}"));
                        }
                    }
                    Err(e) => report(Part::Model, format!("{e:#}")),
                }
                if node.gives.is_empty() {
                    report(Part::Gives, "没有写要交出什么".into());
                }
                if !node.run.is_empty() {
                    report(Part::Commands, "agent 节点用 commands 授权命令，不用 run".into());
                }
            }
            Kind::Command | Kind::Human => {
                if (node.kind == Kind::Human && !node.gives.is_empty())
                    || !node.pass.is_empty()
                    || node.end.is_some()
                    || !node.commands.is_empty()
                    || !node.files.is_empty()
                    || node.agent.is_some()
                {
                    report(Part::Node, "pass、end、commands、files 和 agent 只用于 agent 节点，人工节点没有 gives".into());
                }
                if node.kind == Kind::Command
                    && node
                        .gives
                        .values()
                        .any(|give| matches!(give, Give::Text(_) | Give::Choice { .. }))
                {
                    report(Part::Gives, "命令节点只能交出图片、数值和清单".into());
                }
                if node.kind == Kind::Command && node.run.is_empty() {
                    report(Part::Commands, "没有写要运行的命令".into());
                }
                if node.kind == Kind::Human
                    && (!node.run.is_empty() || node.writes || node.timeout_minutes.is_some())
                {
                    report(Part::Node, "人工节点不能写 run、writes 和 timeout_minutes".into());
                }
            }
        }
        for (name, give) in &node.gives {
            if !valid_id(name) || name == CHANGES || (node.kind == Kind::Command && name == LOG) {
                report(Part::Gives, format!("产出不能叫 {name}"));
            }
            if node.kind == Kind::Agent && matches!(give, Give::Number { .. }) {
                report(Part::Gives, format!("产出 {name}：只有命令节点能交出数值"));
            }
            if matches!(give, Give::Choice { choices, .. } if choices.is_empty()) {
                report(Part::Gives, format!("产出 {name} 没有可选值"));
            }
        }
        for (name, value) in &node.pass {
            match node.gives.get(name) {
                None => report(Part::Pass, format!("通过条件用到的 {name} 不在产出里")),
                Some(Give::Choice { choices, .. }) if !choices.contains(value) => {
                    report(Part::Pass, format!("通过条件 {name} 不可能等于 {value}"));
                }
                Some(Give::Image { .. }) => {
                    report(Part::Pass, format!("通过条件不能用图片产出 {name}"));
                }
                Some(Give::Items { .. }) => {
                    report(Part::Pass, format!("通过条件不能用清单产出 {name}"));
                }
                Some(_) => {}
            }
        }
        if let Some(end) = &node.end {
            match node.gives.get(&end.when) {
                Some(Give::Choice { choices, .. }) => {
                    if end.is.is_empty() {
                        report(Part::Pass, "结束条件没有写取值".into());
                    }
                    for value in end.is.iter().filter(|v| !choices.contains(v)) {
                        report(Part::Pass, format!("结束条件 {} 不可能等于 {value}", end.when));
                    }
                }
                _ => report(Part::Pass, format!("结束条件用到的 {} 不是选项类产出", end.when)),
            }
            if !matches!(node.gives.get(&end.reason), Some(Give::Text(_))) {
                report(Part::Pass, format!("结束理由 {} 不是文字类产出", end.reason));
            }
        }
        if node.timeout_minutes == Some(0) {
            report(Part::Timeout, "超时至少 1 分钟".into());
        }
        if let Some(back) = &node.on_fail {
            let upstream = self.upstream(node);
            if !upstream.contains(back.goto.as_str()) {
                broken(Part::Return, format!(
                    "不通过时只能回到它自己或上游节点，不能回到 {}",
                    back.goto
                ));
            }
            if back.max == 0 {
                report(Part::Return, "回边次数至少为 1".into());
            }
            if let Some(keep) = &back.keep_best
                && !(node.kind == Kind::Command
                    && matches!(node.gives.get(&keep.by), Some(Give::Number { .. })))
            {
                report(
                    Part::Return,
                    format!("keep_best 只用于命令节点，by 要是本节点的数值产出，{} 不是", keep.by),
                );
            }
            for name in &back.send {
                let message = || format!("反馈 {name} 不是它自己或上游的产出");
                if split_ref(name).is_some_and(|(id, _)| id != "run" && !upstream.contains(id)) {
                    broken(Part::Return, message());
                } else if !self.resolves(name) {
                    report(Part::Return, message());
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
