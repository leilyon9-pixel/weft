use crate::files;
use anyhow::{Context, Result, bail, ensure};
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
pub const CONSTRAINTS: &str = "constraints";
const CACHE: &str = "cache";
const EFFORTS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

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
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub run: Vec<String>,
    pub timeout_minutes: Option<u64>,
    pub on_fail: Option<OnFail>,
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
}

#[derive(Clone, Deserialize, Serialize)]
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
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowView {
    pub workflow: Workflow,
    pub bodies: BTreeMap<String, String>,
    #[serde(default)]
    pub edges: Vec<Edge>,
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

// Coordinate local readers with publication across processes, including
// readers of read-only shared directories. No lock files in the Git project.
fn definition_lock(write: bool) -> Result<fs::File> {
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

impl Workflow {
    /// Edit the source only. Preserve inherited effort.
    pub fn edit_node(&mut self, id: &str, body: Option<String>, model: Option<&str>) -> Result<()> {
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
            agent.model = model.into();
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

    fn resolve_roles(&mut self, dir: &Path) -> Result<()> {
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
        let problems = self.problems();
        if !problems.is_empty() {
            bail!("工作流定义有误：\n- {}", problems.join("\n- "));
        }
        Ok(())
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

    fn publish(&self, dir: &Path, original: Option<&Workflow>, create: bool) -> Result<()> {
        self.validate()?;
        let dir = std::path::absolute(dir)?;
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
            ensure!(
                current.bodies == expected.bodies
                    && serde_json::to_vec(&current)? == serde_json::to_vec(expected)?,
                "工作流已在别处修改，请刷新后重试"
            );
        }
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
        if self.name.trim().is_empty() {
            found.push("工作流名称不能为空".into());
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
            if !seen.insert(node.id.to_ascii_lowercase()) {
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
                        if !crate::runtime::executor::ExecutorKind::parse_supported(&agent.executor)
                        {
                            report(format!("不支持执行器 {}", agent.executor));
                        } else if let Err(err) =
                            crate::runtime::executor::resolve(&agent.executor, &agent.model)
                        {
                            // Keep model_problems messaging consistent when provider/model syntax is malformed.
                            if agent.model.contains('/') {
                                report(format!("{err:#}"));
                            }
                        }
                        for problem in model_problems(&agent.model, &agent.effort) {
                            report(problem);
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
