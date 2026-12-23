//! A change to a workflow that a conversation offers: what the model sends,
//! checking it against the definition it was made from, saying in plain words
//! what it does, and the preview. New workflows and edits are the same thing.

use super::*;
use crate::{effort, service_tier};

/// The one proposal tool and stored kind.
pub(super) const KIND: &str = "propose_workflow";

/// The definition a turn is about and may change.
pub(super) struct Current {
    pub dir: PathBuf,
    pub workflow: Workflow,
}

/// A change that passed every check.
pub(super) struct Built {
    /// The directory to change; none for a new workflow.
    target: Option<PathBuf>,
    /// The definition it was made from.
    base: Option<String>,
    renames: BTreeMap<String, String>,
    pub(super) after: Workflow,
    pub(super) changes: Vec<String>,
    pub(super) diff: String,
}

impl Built {
    /// What is stored with the reply.
    pub(super) fn stored(&self, change: Value, step: Option<i64>) -> Value {
        let view = self.after.view();
        json!({
            "kind": KIND, "status": "pending", "change": change, "step": step,
            "target": self.target, "base": self.base, "renames": self.renames,
            "after": {"workflow": view.workflow, "bodies": view.bodies},
            "changes": self.changes, "diff": self.diff,
        })
    }
}

pub(super) fn schema() -> Value {
    json!({"type":"object","required":["summary","workflow"],"additionalProperties":false,
    "properties":{
        "summary":{"type":"string","description":"一两句话说明改了什么"},
        "target":{"type":"string","description":"要改的工作流目录，取自 context；新建填 new。省略表示 context.current 那条，没有则新建"},
        "workflow":{"type":"object","additionalProperties":true,
            "description":"改完后的完整 workflow.json（format、name、nodes，以及原有的 agent、env、commands、requires）。没要求改的字段原样抄回"},
        "bodies":{"type":"object","additionalProperties":{"type":"string"},
            "description":"节点 ID 到完整 Markdown 正文，只给新增的和正文有改动的节点；没给的保持原文。引用共享角色的节点不给"},
        "renames":{"type":"object","additionalProperties":{"type":"string"},
            "description":"改了 ID 的节点：旧 ID 到新 ID"}}})
}

pub(super) fn revision(w: &Workflow) -> Result<String> {
    fingerprint(&serde_json::to_vec(&w.view())?)
}

fn validate_models(before: Option<&Workflow>, w: &Workflow) -> Result<()> {
    for node in w.nodes.iter().filter(|n| n.kind == Kind::Agent) {
        let agent = w.agent(node)?;
        // What is already saved was accepted before, and is not this change's.
        let kept = before.is_some_and(|b| {
            b.node(&node.id)
                .and_then(|old| b.agent(old))
                .is_ok_and(|old| json!(old) == json!(agent))
        });
        if kept {
            continue;
        }
        let (provider, id) = agent.model.split_once('/').context("模型需要写成 提供方/模型")?;
        ensure!(
            !id.contains(['/', ':']) && !id.chars().any(char::is_whitespace),
            "模型 ID 无效"
        );
        if provider != "local" {
            if crate::runtime::provider(provider)? == crate::auth::Provider::Gemini {
                crate::runtime::validate_gemini(id)?;
            }
            effort::check(&agent.executor, &agent.model, &agent.effort)
                .with_context(|| format!("节点 {}", node.id))?;
            service_tier::check(&agent.executor, &agent.model, &agent.service_tier)
                .with_context(|| format!("节点 {}", node.id))?;
        } else {
            crate::runtime::preflight(provider)?;
        }
    }
    Ok(())
}

/// The workflow and bodies of a proposal, as it would be saved.
fn bundle(data: &Value) -> Result<Workflow> {
    let mut w: Workflow = serde_json::from_value(data["workflow"].clone())?;
    w.bodies = serde_json::from_value(data["bodies"].clone())?;
    w.validate()?;
    Ok(w)
}

/// What the proposal saves. Proposals made before `after` was stored carry the
/// whole new workflow in `change`.
pub(super) fn result_of(proposal: &Value) -> Result<Workflow> {
    ensure!(proposal["kind"] == KIND, "这是旧版提案，请让 AI 重新提一次");
    bundle(proposal.get("after").unwrap_or(&proposal["change"]))
}

/// Recompute all edges from the validated definition, never from model data.
pub fn preview(proposal: &Value) -> Result<WorkflowView> {
    Ok(result_of(proposal)?.view())
}

/// The directory `named` stands for, among the ones the model was told about.
fn resolve_target(root: &Path, current: Option<&Current>, named: &str) -> Result<PathBuf> {
    let same = |a: &Path, b: &Path| {
        a.canonicalize()
            .is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
    };
    let path = std::path::absolute(root.join(named))?;
    if let Some(current) = current
        && same(&path, &current.dir)
    {
        return Ok(current.dir.clone());
    }
    discover(root)?
        .into_iter()
        .find(|entry| same(&path, &entry.path))
        .map(|entry| entry.path)
        .with_context(|| format!("工程里没有工作流目录 {named}"))
}

/// Checks the model's `change` and works out what it does.
pub(super) fn build(root: &Path, current: Option<&Current>, change: &Value) -> Result<Built> {
    let target = match change["target"].as_str() {
        Some("new") => None,
        Some(named) if !named.is_empty() => Some(resolve_target(root, current, named)?),
        _ => current.map(|c| c.dir.clone()),
    };
    let before = match (&target, current) {
        (Some(dir), Some(current)) if *dir == current.dir => Some(current.workflow.clone()),
        (Some(dir), _) => Some(Workflow::load(dir)?),
        (None, _) => None,
    };
    let renames: BTreeMap<String, String> = match change.get("renames") {
        Some(value) if !value.is_null() => {
            serde_json::from_value(value.clone()).context("renames 应是旧 ID 到新 ID")?
        }
        _ => BTreeMap::new(),
    };
    let renames: BTreeMap<_, _> = renames.into_iter().filter(|(a, b)| a != b).collect();
    ensure!(
        before.is_some() || renames.is_empty(),
        "新建工作流不需要 renames"
    );

    let mut after: Workflow =
        serde_json::from_value(change["workflow"].clone()).context("workflow 格式有误")?;
    // The same definition under the new IDs, to compare against.
    let mut renamed = before.clone();
    if let Some(renamed) = &mut renamed {
        for (old, new) in &renames {
            ensure!(renamed.node(new).is_err(), "节点 {new} 已存在，不能改成这个 ID");
            renamed.rename_node(old, new)?;
            ensure!(after.node(new).is_ok(), "renames 里的 {new} 不在节点中");
        }
    }
    let given: BTreeMap<String, String> = match change.get("bodies") {
        Some(value) if !value.is_null() => {
            serde_json::from_value(value.clone()).context("bodies 应是节点 ID 到正文")?
        }
        _ => BTreeMap::new(),
    };
    for id in given.keys() {
        ensure!(after.node(id).is_ok(), "bodies 里的 {id} 不在节点中");
    }
    for node in &after.nodes {
        let body = given
            .get(&node.id)
            .or_else(|| renamed.as_ref().and_then(|w| w.bodies.get(&node.id)));
        if let Some(body) = body {
            after.bodies.insert(node.id.clone(), body.clone());
        }
    }
    ensure!(
        !after.name.contains(['/', '\\', ':']) && !matches!(after.name.as_str(), "." | ".." | ".git"),
        "工作流名称需要是单个目录名"
    );
    let dir = match &target {
        Some(dir) => dir.clone(),
        None => {
            let dir = root.join("workflows").join(&after.name);
            ensure!(!dir.try_exists()?, "同名工作流目录已存在，请换一个名称");
            dir
        }
    };
    after.resolve_roles(&dir)?;
    for node in after.nodes.iter().filter(|n| n.role.is_some()) {
        ensure!(
            given
                .get(&node.id)
                .is_none_or(|body| after.bodies.get(&node.id) == Some(body)),
            "节点 {} 引用共享角色，正文不能单独改",
            node.id
        );
    }
    for node in &after.nodes {
        ensure!(
            after.bodies.get(&node.id).is_some_and(|b| !b.trim().is_empty()),
            "节点 {}：缺少正文",
            node.id
        );
    }
    ensure!(
        after
            .env
            .keys()
            .all(|k| !k.to_ascii_uppercase().ends_with("API_KEY")),
        "工作流不得配置 API Key"
    );
    after.validate()?;
    validate_models(renamed.as_ref(), &after)?;
    if let Some(issue) = after.role_issues(&dir).first() {
        bail!("{}", issue.message);
    }
    ensure!(
        before.as_ref().is_none_or(|b| !b.same_as(&after)),
        "提案没有任何改动"
    );
    Ok(Built {
        base: before.as_ref().map(revision).transpose()?,
        changes: changes(renamed.as_ref(), &after, &renames),
        diff: full_diff(renamed.as_ref(), &after)?,
        target,
        renames,
        after,
    })
}

/// What went wrong, naming steps by their titles.
pub(super) fn plain(error: &anyhow::Error, change: &Value) -> String {
    let mut text = format!("{error:#}");
    for node in change["workflow"]["nodes"].as_array().into_iter().flatten() {
        if let (Some(id), Some(title)) = (node["id"].as_str(), node["title"].as_str()) {
            text = text.replace(&format!("节点 {id}"), &format!("「{title}」这一步"));
        }
    }
    text
}

fn tier_name(tier: &str) -> &str {
    service_tier::ALL
        .iter()
        .find(|(id, _)| *id == tier)
        .map_or(tier, |(_, name)| name)
}

fn effort_name(level: &str) -> &str {
    effort::ALL
        .iter()
        .find(|(id, _)| *id == level)
        .map_or(level, |(_, name)| name)
}

fn title_of<'a>(w: &'a Workflow, id: &'a str) -> &'a str {
    w.node(id).map_or(id, |n| n.title.as_str())
}

fn source_name(w: &Workflow, reference: &str) -> String {
    let Some((node, output)) = split_ref(reference) else {
        return reference.into();
    };
    if reference == REQUIREMENT {
        return "需求".into();
    }
    if reference == ITEM {
        return "当前项".into();
    }
    let output = match output {
        COMMENT => "备注",
        CONSTRAINTS => "约束",
        CHANGES => "代码改动",
        LOG => "运行记录",
        other => return format!("「{}」的 {other}", title_of(w, node)),
    };
    format!("「{}」的{output}", title_of(w, node))
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    let joined = items.into_iter().collect::<Vec<_>>().join("、");
    if joined.is_empty() {
        "无".into()
    } else {
        joined
    }
}

fn command_line(argv: &[String]) -> String {
    argv.join(" ")
}

/// The model settings that differ, in words.
fn agent_changes(who: &str, old: &Value, new: &Value, out: &mut Vec<String>) {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let tier = |v: &Value| v["service_tier"].as_str().unwrap_or(service_tier::FOLLOW).to_owned();
    let (a, b) = (text(old, "model"), text(new, "model"));
    if a != b {
        out.push(format!("{who}模型 {a} → {b}"));
    }
    let (a, b) = (text(old, "effort"), text(new, "effort"));
    if a != b {
        out.push(format!("{who}推理强度 {} → {}", effort_name(&a), effort_name(&b)));
    }
    let (a, b) = (tier(old), tier(new));
    if a != b {
        out.push(format!("{who}服务档 {} → {}", tier_name(&a), tier_name(&b)));
    }
    let (a, b) = (text(old, "executor"), text(new, "executor"));
    if a != b {
        out.push(format!("{who}执行器 {a} → {b}"));
    }
}

fn keep_text(keep: Option<&KeepBest>) -> Option<String> {
    keep.map(|keep| {
        let way = match keep.better {
            Better::Higher => "高",
            Better::Lower => "低",
        };
        format!("按 {}（越{way}越好）退回最好的一轮", keep.by)
    })
}

fn node_changes(w: &Workflow, before: &Workflow, old: &Node, new: &Node, out: &mut Vec<String>) {
    let who = format!("「{}」：", new.title);
    if old.title != new.title {
        out.push(format!("「{}」改名为「{}」", old.title, new.title));
    }
    if old.kind != new.kind {
        out.push(format!("{who}换成了{}步骤", kind_name(new.kind)));
    }
    match (&old.on_fail, &new.on_fail) {
        (None, Some(back)) => out.push(format!(
            "{who}不通过时打回到「{}」，最多 {} 次{}",
            title_of(w, &back.goto),
            back.max,
            keep_text(back.keep_best.as_ref())
                .map_or_else(String::new, |keep| format!("，{keep}"))
        )),
        (Some(_), None) => out.push(format!("{who}不通过时不再打回")),
        (Some(a), Some(b)) => {
            if a.goto != b.goto {
                out.push(format!(
                    "{who}打回到「{}」→「{}」",
                    title_of(w, &a.goto),
                    title_of(w, &b.goto)
                ));
            }
            if a.max != b.max {
                out.push(format!("{who}最多打回 {} 次 → {} 次", a.max, b.max));
            }
            if a.keep_best != b.keep_best {
                let show = |keep: &Option<KeepBest>| {
                    keep_text(keep.as_ref()).unwrap_or_else(|| "保留改动".into())
                };
                out.push(format!(
                    "{who}打回时{} → {}",
                    show(&a.keep_best),
                    show(&b.keep_best)
                ));
            }
            if a.send != b.send {
                let names = |w, send: &[String]| list(send.iter().map(|r| source_name(w, r)));
                out.push(format!(
                    "{who}打回时带回的内容 {} → {}",
                    names(before, &a.send),
                    names(w, &b.send)
                ));
            }
        }
        (None, None) => {}
    }
    if old.each != new.each {
        out.push(match &new.each {
            Some(each) => format!("{who}{}", each_text(w, each)),
            None => format!("{who}不再逐项循环"),
        });
    }
    if old.has_agent() || new.has_agent() {
        let agent = |w: &Workflow, n| json!(w.agent(n).ok());
        agent_changes(&who, &agent(before, old), &agent(w, new), out);
    }
    for added in new.reads.iter().filter(|r| !old.reads.contains(r)) {
        out.push(format!("{who}现在会读取{}", source_name(w, added)));
    }
    for gone in old.reads.iter().filter(|r| !new.reads.contains(r)) {
        out.push(format!("{who}不再读取{}", source_name(before, gone)));
    }
    if old.writes != new.writes {
        let now = if new.writes { "现在会改代码" } else { "不再改代码" };
        out.push(format!("{who}{now}"));
    }
    if old.run != new.run {
        out.push(format!(
            "{who}运行的命令 {} → {}",
            list(old.run.clone()),
            list(new.run.clone())
        ));
    }
    if old.commands != new.commands {
        out.push(format!(
            "{who}可用命令 {} → {}",
            list(old.commands.clone()),
            list(new.commands.clone())
        ));
    }
    if old.files != new.files {
        out.push(format!(
            "{who}参考文件 {} → {}",
            list(old.files.clone()),
            list(new.files.clone())
        ));
    }
    if old.timeout_minutes != new.timeout_minutes {
        let show = |t: Option<u64>| t.map_or("默认".into(), |t| format!("{t} 分钟"));
        out.push(format!(
            "{who}超时 {} → {}",
            show(old.timeout_minutes),
            show(new.timeout_minutes)
        ));
    }
    if json!(old.gives) != json!(new.gives) {
        out.push(format!(
            "{who}要交出的内容改为 {}",
            list(new.gives.keys().cloned())
        ));
    }
    if old.pass != new.pass {
        let show = |n: &Node| list(n.pass.iter().map(|(k, v)| format!("{k}={v}")));
        out.push(format!("{who}通过条件 {} → {}", show(old), show(new)));
    }
    if json!(old.end) != json!(new.end) {
        let show = |n: &Node| n.end.as_ref().map_or("无".into(), end_text);
        out.push(format!("{who}结束条件 {} → {}", show(old), show(new)));
    }
    if (&old.role, &old.bind, &old.knowledge) != (&new.role, &new.bind, &new.knowledge) {
        out.push(format!(
            "{who}共享角色设置改了（{}）",
            new.role.as_deref().unwrap_or("不再引用")
        ));
    }
    if before.bodies.get(&old.id) != w.bodies.get(&new.id) {
        out.push(format!("{who}改了说明正文"));
    }
}

fn each_text(w: &Workflow, each: &Each) -> String {
    format!(
        "通过后按{}做下一项，从「{}」开始",
        source_name(w, &each.list),
        title_of(w, &each.goto)
    )
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Agent => " AI ",
        Kind::Command => "运行命令",
        Kind::Human => "人工确认",
    }
}

fn end_text(end: &End) -> String {
    format!("{} 为 {} 时结束运行", end.when, end.is.join("、"))
}

/// A step that was not there, and where it goes.
fn added(w: &Workflow, node: &Node) -> String {
    // Only the steps right before it: one that another of them already waits
    // for goes without saying.
    let sources = w.sources(node);
    let after: Vec<_> = sources
        .iter()
        .filter(|id| {
            !sources.iter().any(|other| {
                other != *id && w.node(other).is_ok_and(|n| w.upstream(n).contains(*id))
            })
        })
        .map(|id| format!("「{}」", title_of(w, id)))
        .collect();
    let mut place = if after.is_empty() {
        "拿到需求就开始".to_owned()
    } else {
        format!("在{}之后", after.join("、"))
    };
    if let Some(back) = &node.on_fail {
        place += &format!("，不通过时打回到「{}」最多 {} 次", title_of(w, &back.goto), back.max);
    }
    if let Some(end) = &node.end {
        place += &format!("，{}", end_text(end));
    }
    if let Some(each) = &node.each {
        place += &format!("，{}", each_text(w, each));
    }
    if node.has_agent()
        && let Ok(agent) = w.agent(node)
    {
        place += &format!("，用 {}", agent.model);
    }
    format!(
        "新增{}步骤「{}」（{place}）",
        kind_name(node.kind),
        node.title
    )
}

/// What the change does, one line each, in the words the canvas uses.
pub(super) fn changes(
    before: Option<&Workflow>,
    after: &Workflow,
    renames: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(before) = before else {
        out.push(format!("新建工作流「{}」", after.name));
        out.push(format!(
            "步骤：{}",
            after
                .order()
                .iter()
                .map(|n| n.title.as_str())
                .collect::<Vec<_>>()
                .join(" → ")
        ));
        for node in &after.nodes {
            if let Some(back) = &node.on_fail {
                out.push(format!(
                    "「{}」不通过时打回到「{}」，最多 {} 次",
                    node.title,
                    title_of(after, &back.goto),
                    back.max
                ));
            }
            if let Some(each) = &node.each {
                out.push(format!("「{}」{}", node.title, each_text(after, each)));
            }
        }
        for (name, argv) in &after.commands {
            out.push(format!("本地命令 {name}：{}", command_line(argv)));
        }
        for check in &after.requires {
            out.push(format!("运行前检查「{}」：{}", check.name, command_line(&check.run)));
        }
        return out;
    };
    if before.name != after.name {
        out.push(format!("工作流改名：{} → {}", before.name, after.name));
    }
    if before.replan != after.replan {
        let now = if after.replan { "打开" } else { "关闭" };
        out.push(format!("{now}自主改计划"));
    }
    let (old, new) = (json!(before), json!(after));
    agent_changes("默认", &old["agent"], &new["agent"], &mut out);
    for name in before
        .commands
        .keys()
        .chain(after.commands.keys())
        .collect::<BTreeSet<_>>()
    {
        match (before.commands.get(name), after.commands.get(name)) {
            (None, Some(argv)) => out.push(format!("新增命令 {name}：{}", command_line(argv))),
            (Some(_), None) => out.push(format!("删除命令 {name}")),
            (Some(a), Some(b)) if a != b => out.push(format!(
                "命令 {name}：{} → {}",
                command_line(a),
                command_line(b)
            )),
            _ => {}
        }
    }
    if before.env != after.env {
        out.push("环境变量改了".into());
    }
    if old["requires"] != new["requires"] {
        out.push("运行前检查改了".into());
    }
    for (id_before, id_after) in renames {
        out.push(format!(
            "「{}」的内部名称 {id_before} → {id_after}",
            title_of(after, id_after)
        ));
    }
    for node in &after.nodes {
        match before.node(&node.id) {
            Ok(old) => node_changes(after, before, old, node, &mut out),
            Err(_) => out.push(added(after, node)),
        }
    }
    for node in &before.nodes {
        if after.node(&node.id).is_err() {
            out.push(format!("删除步骤「{}」", node.title));
        }
    }
    let kept = |w: &Workflow, other: &Workflow| -> Vec<String> {
        w.nodes
            .iter()
            .filter(|n| other.node(&n.id).is_ok())
            .map(|n| n.id.clone())
            .collect()
    };
    if kept(before, after) != kept(after, before) {
        out.push("调整了步骤顺序".into());
    }
    if out.is_empty() {
        out.push("定义有其他改动".into());
    }
    out
}

/// A node with the body and the model it goes by.
pub(super) fn describe(w: &Workflow, id: &str) -> Result<Value> {
    let node = w.node(id)?;
    let mut data = json!(node);
    if node.kind == Kind::Agent {
        data["agent"] = json!(w.agent(node)?);
    }
    data["body"] = json!(w.instructions(node)?);
    Ok(data)
}

fn diff(before: &Value, after: &Value) -> String {
    let mut result = String::new();
    let keys: BTreeSet<_> = [before, after]
        .iter()
        .flat_map(|v| v.as_object().into_iter().flatten().map(|(k, _)| k))
        .collect();
    for key in keys {
        let (old, new) = (&before[key], &after[key]);
        if old == new {
            continue;
        }
        result.push_str(&format!("@@ {key} @@\n"));
        for (prefix, value) in [("-", old), ("+", new)] {
            if value.is_null() {
                continue;
            }
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            for line in text.split('\n') {
                result.push_str(&format!("{prefix} {line}\n"));
            }
        }
    }
    result
}

/// Every field that differs. A new workflow is shown whole.
pub(super) fn full_diff(before: Option<&Workflow>, after: &Workflow) -> Result<String> {
    let Some(before) = before else {
        return Ok(serde_json::to_string_pretty(&after.view())?);
    };
    let shell = |w: &Workflow| {
        let mut value = json!(w);
        value.as_object_mut().map(|o| o.remove("nodes"));
        value
    };
    let mut result = diff(&shell(before), &shell(after));
    let ids: BTreeSet<_> = before
        .nodes
        .iter()
        .chain(&after.nodes)
        .map(|n| n.id.as_str())
        .collect();
    for id in ids {
        let node = |w: &Workflow| describe(w, id).unwrap_or_else(|_| json!({}));
        let changed = diff(&node(before), &node(after));
        if !changed.is_empty() {
            result.push_str(&format!("=== {id} ===\n{changed}"));
        }
    }
    Ok(result)
}
