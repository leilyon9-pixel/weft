use super::{Step, StepStatus, Trigger, Workflow, agent, total};
use crate::runner::Limit;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn load(dir: &Path, nodes: Value) -> Result<Workflow> {
    fs::create_dir_all(dir.join("nodes"))?;
    for node in nodes.as_array().context("nodes")? {
        let id = node["id"].as_str().context("id")?;
        fs::write(dir.join("nodes").join(format!("{id}.md")), "做事")?;
    }
    fs::write(
        dir.join("workflow.json"),
        json!({
            "format": 1, "name": "测试",
            "agent": {"executor":"pi","model":"anthropic/claude-haiku-5-5","effort":"off"},
            "commands": {"commit": ["git","commit","-F","{make.message}"], "ok": ["git","--version"]},
            "nodes": nodes,
        })
        .to_string(),
    )?;
    Workflow::load(dir)
}

#[test]
fn weft_dev_uses_single_loops_and_keeps_human_approval() -> Result<()> {
    let workflow = Workflow::load(Path::new("workflows/weft-dev"))?;
    for node in &workflow.nodes {
        if node.kind == super::Kind::Agent {
            assert!(workflow.agent(node).is_ok(), "{}", node.id);
            assert!(!workflow.instructions(node)?.contains("dispatch"));
        }
    }
    assert!(workflow.node("approve")?.kind == super::Kind::Human);
    assert!(
        workflow
            .sources(workflow.node("implement")?)
            .contains("approve")
    );
    Ok(())
}

#[test]
fn every_definition_problem_is_listed_at_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let error = load(
        dir.path(),
        json!([
            {"id":"make","title":"做","kind":"agent","reads":["plan.text"],
             "commands":["commit"],"gives":{"message":"说明"},"pass":{"verdict":"pass"}},
            {"id":"save","title":"存","kind":"command","run":["commit","push"],
             "on_fail":{"goto":"make","max":1},"end":{"when":"message","is":["x"],"reason":"message"}},
            {"id":"pick","title":"选","kind":"agent","gives":{"verdict":{"choices":["做"],"about":"结论"}},
             "end":{"when":"verdict","is":["不做"],"reason":"verdict"}},
        ]),
    )
    .err()
    .context("有问题的定义应被拒绝")?
    .to_string();
    for expected in [
        "读取的 plan.text 不存在",
        "命令 commit 引用了 make.message，不能授权给 agent",
        "通过条件用到的 verdict 不在产出里",
        "命令 commit 引用了 make.message，需要写进 reads",
        "命令 push 没有定义",
        "不能回到 make",
        "只用于 agent 节点",
        "结束条件 verdict 不可能等于 不做",
        "结束理由 verdict 不是文字类产出",
    ] {
        assert!(error.contains(expected), "缺少“{expected}”：\n{error}");
    }
    Ok(())
}

#[test]
fn node_agents_replace_the_whole_default() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let node = |agent: Value| json!({"id":"make","title":"做","kind":"agent","gives":{"text":"内容"},"agent":agent});
    let error = load(
        dir.path(),
        json!([node(json!({
            "executor":"pi","model":"sonnet","effort":"huge",
        }))]),
    )
    .err()
    .context("写错的 agent 应被拒绝")?
    .to_string();
    for expected in ["模型需要写成 提供方/模型", "强度只能是"] {
        assert!(error.contains(expected), "缺少“{expected}”：\n{error}");
    }

    assert!(
        load(
            dir.path(),
            json!([node(json!({
                "executor":"pi","model":"anthropic/claude-opus-5-5","effort":"medium",
                "worker":{"model":"anthropic/claude-sonnet-5-5","effort":"medium"},
            }))]),
        )
        .is_err()
    );

    let workflow = load(
        dir.path(),
        json!([
            node(json!({"executor":"pi","model":"anthropic/claude-opus-5-5","effort":"medium"})),
            {"id":"other","title":"继承","kind":"agent","gives":{"text":"内容"}},
        ]),
    )?;
    let make = workflow.agent(workflow.node("make")?)?;
    assert_eq!(make.model, "anthropic/claude-opus-5-5");
    assert_eq!(make.effort, "medium");
    let other = workflow.agent(workflow.node("other")?)?;
    assert_eq!(other.model, "anthropic/claude-haiku-5-5");
    assert_eq!(other.effort, "off");
    Ok(())
}

#[test]
fn order_follows_reads_and_cycles_are_rejected() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let node = |id: &str, reads: Value| json!({"id":id,"title":id,"kind":"agent","reads":reads,"gives":{"text":"内容"}});
    let workflow = load(
        dir.path(),
        json!([
            node("b", json!(["a.text"])),
            node("a", json!(["run.requirement"]))
        ]),
    )?;
    let order: Vec<_> = workflow.order().iter().map(|n| n.id.as_str()).collect();
    assert_eq!(order, ["a", "b"]);
    let error = load(
        dir.path(),
        json!([node("b", json!(["a.text"])), node("a", json!(["b.text"]))]),
    )
    .err()
    .context("环应被拒绝")?;
    assert!(error.to_string().contains("互相依赖：b、a"));
    Ok(())
}

fn step(usage: Value) -> Step {
    Step {
        id: 1,
        node: "make".into(),
        attempt: 1,
        superseded: false,
        trigger: Trigger::Forward,
        cause: None,
        status: StepStatus::Passed,
        before: String::new(),
        after: String::new(),
        more: 0,
        reason: String::new(),
        ending: None,
        activity: String::new(),
        denied: json!([]),
        usage,
        started: String::new(),
        finished: None,
        item: None,
    }
}

#[test]
fn totals_add_every_step_and_count_missing_figures_as_zero() {
    let empty = total(&[step(json!({})), step(json!({}))]);
    assert_eq!((empty.tokens(), empty.cost), (0, 0.));

    let steps = [
        step(json!({"input":100,"output":10,"cache_read":5,"cache_write":1,"cost":0.5})),
        step(json!({})),
        step(json!({"input":20,"cost":0.25})),
    ];
    let sum = total(&steps);
    assert_eq!(
        (sum.input, sum.output, sum.cache_read, sum.cache_write),
        (120, 10, 5, 1)
    );
    assert_eq!(sum.tokens(), 136);
    assert_eq!(sum.cost, 0.75);
}

#[test]
fn nothing_is_sent_unless_the_extension_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let workflow = load(
        &dir.path().join("workflow"),
        json!([{"id":"make","title":"做","kind":"agent","gives":{"message":"说明"}}]),
    )?;
    let node = workflow.node("make")?;
    let setup = workflow.agent(node)?;
    let job = agent::Job {
        emit: &|_, _| Ok(()),
        executor: &setup.executor,
        model: &setup.model,
        effort: &setup.effort,
        service_tier: &setup.service_tier,
        writes: false,
        schema: agent::schema(node),
        product: dir.path(),
        dir: dir.path(),
        system: "系统",
        prompt: "任务",
        commands: BTreeMap::new(),
        env: &BTreeMap::new(),
        readable: vec![],
        isolate_workflows: true,
        allowed_files: vec![],
        allow_extra_usage: false,
        limit: Limit {
            cancel: Arc::new(AtomicBool::new(false)),
            timeout: Duration::from_secs(60),
        },
    };
    // Exercise the extension handshake itself without touching live OAuth.
    let adapter = crate::runtime::ModelConfig {
        provider: "anthropic",
        model: "claude-haiku-5-5".into(),
        client: None,
    };
    for broken in ["throw new Error('坏了')", "export default function () {}"] {
        assert!(agent::start(&job, &["read"], broken, &adapter).is_err());
    }
    Ok(())
}

#[test]
fn existing_db_upgrades_and_observers_see_incremental_changes() -> Result<()> {
    use super::store::*;
    let home = tempfile::tempdir()?;
    let path = home.path();
    let db = Store::open(path)?;
    db.add_run(1, "old", path, path, "task", "base", "branch")?;
    db.set_run(1, RunStatus::Done, None)?;
    drop(db);
    rusqlite::Connection::open(path.join("flow.sqlite"))?
        .execute_batch("DROP TABLE step_events; DROP TABLE messages; DROP TABLE superseded;")?;
    let writer = Store::open(path)?;
    let reader = Store::open(path)?;
    assert_eq!(reader.run(1)?.name, "old");
    let before = reader.data_version()?;
    let step = writer.add_step(
        &NewStep {
            run: 1,
            node: "a",
            trigger: Trigger::Forward,
            cause: None,
            status: StepStatus::Waiting,
            definition: "def",
            before: "tree",
            item: None,
        },
        &[],
    )?;
    let version = writer.data_version()?;
    writer.event(step, "text_delta", json!({"delta":"visible"}))?;
    assert_ne!(writer.data_version()?, version);
    assert_ne!(reader.data_version()?, before);
    let events = reader.events(step, 1)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["delta"], "visible");
    assert!(reader.events(step, events[0].seq)?.is_empty());
    Ok(())
}

/// The message tables as v0.2 created and wrote them.
const V02_MESSAGES: &str = "
CREATE TABLE messages(
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, project TEXT NOT NULL, workflow TEXT,
  run_id INTEGER REFERENCES runs(id), node_id TEXT, role TEXT NOT NULL, content TEXT NOT NULL,
  proposal_json TEXT, created TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE INDEX conversation ON messages(scope,project,workflow,run_id,node_id,id);
CREATE TABLE chat_proposals(message INTEGER PRIMARY KEY REFERENCES messages(id));
";
const V02_INSERT: &str = "INSERT INTO messages(scope,project,workflow,run_id,node_id,role,content,proposal_json,created)
    VALUES(?,?,?,?,?,?,?,?,?)";

#[test]
fn old_histories_become_conversations_and_later_old_writes_join_them() -> Result<()> {
    use super::Scope;
    use super::store::*;
    let home = tempfile::tempdir()?;
    let path = home.path();
    let db = Store::open(path)?;
    db.add_run(1, "old", path, path, "task", "base", "branch")?;
    db.set_run(1, RunStatus::Done, None)?;
    drop(db);
    let old = rusqlite::Connection::open(path.join("flow.sqlite"))?;
    old.execute_batch(&format!(
        "DROP TABLE chat_proposals; DROP TABLE messages; DROP TABLE conversations; {V02_MESSAGES}"
    ))?;
    let (one, two) = (path.join("one"), path.join("two"));
    let text = |p: &Path| std::path::absolute(p).unwrap().to_str().unwrap().to_owned();
    let workflow = text(&one.join("flow"));
    let proposal = json!({"kind":"propose_node","status":"pending","change":{}}).to_string();
    let insert = |scope: &str, project: &Path, node: bool, run: Option<i64>, role: &str, content: &str, proposal: Option<&str>| {
        old.execute(
            V02_INSERT,
            rusqlite::params![
                scope,
                text(project),
                node.then_some(&workflow),
                run,
                node.then_some("a"),
                role,
                content,
                proposal,
                "2026-01-02 03:04:05",
            ],
        )
    };
    insert("architect", &one, false, None, "user", "建图问题\n细节", None)?;
    insert("architect", &two, false, None, "user", "另一个工程", None)?;
    insert("node", &one, true, None, "user", "节点问题", None)?;
    insert("node", &one, true, Some(1), "user", "运行里的问题", None)?;
    insert("architect", &one, false, None, "assistant", "建图回答", None)?;
    insert("node", &one, true, None, "assistant", "节点提案", Some(&proposal))?;
    let proposed = old.last_insert_rowid();
    old.execute("INSERT INTO chat_proposals(message) VALUES(?)", [proposed])?;

    let db = Store::open(path)?;
    let contents = |id| -> Result<Vec<String>> {
        Ok(db.messages(id)?.into_iter().map(|m| m.message.content).collect())
    };
    let architect = Scope::Architect { project: one.clone() };
    let node = |run_id| Scope::Node {
        project: one.clone(),
        workflow: one.join("flow"),
        run_id,
        node_id: "a".into(),
    };
    let id = |scope: &Scope| -> Result<i64> { db.latest_conversation(scope)?.context("缺少对话") };
    assert_eq!(db.conversations(None)?.len(), 4);
    assert_eq!(db.conversations(Some(&one))?.len(), 3);
    assert_eq!(db.conversations(Some(&two))?[0].title, "另一个工程");
    assert_eq!(contents(id(&architect)?)?, ["建图问题\n细节", "建图回答"]);
    assert_eq!(contents(id(&node(None))?)?, ["节点问题", "节点提案"]);
    assert_eq!(contents(id(&node(Some(1)))?)?, ["运行里的问题"]);
    let adopted = db.conversation(id(&architect)?)?;
    assert_eq!((adopted.title.as_str(), adopted.updated.as_str()), ("建图问题", "2026-01-02 03:04:05"));
    assert_eq!(adopted.scope, Scope::Architect { project: text(&one).into() });
    assert_eq!(db.proposal(proposed)?.0, db.conversation(id(&node(None))?)?.scope);

    // An old program still writes, into what it sees as one history per scope.
    let newer = db.create_conversation(&architect, "新的", "", "", "")?;
    insert("architect", &one, false, None, "user", "旧版又问", None)?;
    insert("architect", &two, false, None, "assistant", "旧版又答", None)?;
    drop(db);
    let db = Store::open(path)?;
    assert_eq!(db.conversations(None)?.len(), 5);
    assert_eq!(db.messages(newer)?[0].message.content, "旧版又问");
    assert_eq!(db.messages(adopted.id)?.len(), 2);
    let other = db.conversations(Some(&two))?;
    assert_eq!((other.len(), db.messages(other[0].id)?.len()), (1, 2));
    drop(db);

    // With nothing to adopt, opening takes no write lock. Holding the run
    // lock keeps the unrelated recovery of cut-off runs out of the way.
    let db = Store::open(path)?;
    let _running = db.lock()?;
    old.execute_batch("BEGIN IMMEDIATE")?;
    let started = std::time::Instant::now();
    Store::open(path)?;
    assert!(started.elapsed() < Duration::from_secs(2));
    old.execute_batch("ROLLBACK")?;
    Ok(())
}

#[test]
fn concurrent_readers_never_mix_workflow_generations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let mut workflow = load(dir, json!([{"id":"a","title":"做事","kind":"human"}]))?;
    std::thread::scope(|scope| -> Result<()> {
        let writer = scope.spawn(move || -> Result<()> {
            for i in 0..8 {
                workflow.nodes[0].title = i.to_string();
                workflow.bodies.insert("a".into(), i.to_string());
                workflow.save(dir)?;
            }
            Ok(())
        });
        for _ in 0..16 {
            let view = Workflow::load(dir)?;
            assert_eq!(view.nodes[0].title, view.bodies["a"]);
        }
        writer.join().unwrap()
    })?;
    // Simulate a process exiting after one replacement.
    let previous = dir.join(".weft-previous");
    fs::create_dir_all(previous.join("nodes"))?;
    for file in ["workflow.json", "nodes/a.md"] {
        fs::copy(dir.join(file), previous.join(file))?;
    }
    fs::write(dir.join("nodes/a.md"), "unfinished")?;
    assert_eq!(Workflow::load(dir)?.bodies["a"], "7");
    Ok(())
}

#[cfg(windows)]
#[test]
fn failed_manifest_replacement_rolls_back_markdown() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let mut workflow = load(dir, json!([{"id":"a","title":"做事","kind":"human"}]))?;
    workflow.bodies.insert("a".into(), "新正文".into());
    let _locked = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(dir.join("workflow.json"))?;
    assert!(workflow.save(dir).is_err());
    assert_eq!(fs::read_to_string(dir.join("nodes/a.md"))?, "做事");
    assert!(!dir.join(".weft-previous").exists());
    Ok(())
}

#[test]
fn weft_dev_edges_carry_bound_outputs() -> Result<()> {
    let view = Workflow::load(Path::new("workflows/weft-dev"))?.view();
    let find = |from: &str, to: &str, back: bool| {
        view.edges
            .iter()
            .find(|e| e.from == from && e.to == to && e.back == back)
            .map(|e| e.items.clone())
    };
    assert_eq!(
        find("approve", "implement", false),
        Some(vec!["constraints".into()])
    );
    assert_eq!(
        find("approve", "review", false),
        Some(vec!["constraints".into()])
    );
    assert_eq!(
        find("implement", "commit", false),
        Some(vec!["changes".into(), "commit_message".into()])
    );
    assert_eq!(
        find("approve", "plan", true),
        Some(vec!["plan.plan".into(), "approve.comment".into()])
    );
    Ok(())
}

#[test]
fn repo_roles_are_shared_by_weft_dev_and_cli_check() -> Result<()> {
    let roles = super::discover_roles(Path::new("."))?;
    let review = roles
        .iter()
        .find(|r| r.id == "independent-review")
        .context("缺少 independent-review 共享角色")?;
    assert_eq!(review.version, "1.0.0");
    assert!(review.used_by.iter().any(|u| u.workflow == "Weft 开发"));
    assert!(review.used_by.iter().any(|u| u.workflow == "CLI 版本核对"));
    let cli_check = Workflow::load(Path::new("workflows/cli-check"))?;
    assert_eq!(cli_check.node("review")?.role.as_deref(), Some("independent-review@1.0.0"));
    Ok(())
}

#[test]
fn changing_the_model_drops_only_an_executor_that_cannot_run_it() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let node = json!({"id":"a","title":"实现","kind":"agent","gives":{"result":"结果"},
        "agent":{"executor":"codex","model":"openai-codex/gpt-6.2-sol","effort":"medium"}});
    let original = load(dir, json!([node]))?;
    for (model, executor) in [
        ("openai-codex/gpt-6.3-astra", "codex"),
        ("anthropic/claude-opus-5-5", "auto"),
        ("google/gemini-4-neon", "auto"),
    ] {
        let mut draft = original.clone();
        draft.edit_node("a", None, Some(model), Some("high"))?;
        draft.save_checked(dir, None)?;
        let saved = Workflow::load(dir)?;
        let agent = saved.agent(saved.node("a")?)?;
        assert_eq!(
            (agent.model.as_str(), agent.executor.as_str(), agent.effort.as_str()),
            (model, executor, "high")
        );
    }
    Ok(())
}

#[test]
fn saving_a_stale_editor_cannot_overwrite_an_external_change() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let original = load(dir, json!([{"id":"a","title":"核对","kind":"human"}]))?;
    let mut draft = original.clone();
    draft.edit_node("a", Some("草稿".into()), None, None)?;
    fs::write(dir.join("nodes/a.md"), "外部编辑")?;
    let error = draft.save_checked(dir, Some(&original)).unwrap_err();
    assert!(error.to_string().contains("在别处修改"));
    assert_eq!(Workflow::load(dir)?.bodies["a"], "外部编辑");
    Ok(())
}

#[test]
fn a_node_conversation_goes_by_its_node_until_the_user_names_it() -> Result<()> {
    use super::{Flow, Message, Scope, Speaker, Workflow};
    let home = tempfile::tempdir()?;
    let repo = tempfile::tempdir()?;
    crate::sys::git(repo.path(), &["init"])?;
    let dir = Workflow::create_blank(repo.path(), "demo", super::DEFAULT_MODEL, "medium")?;
    let title = Workflow::load(&dir)?.node("step1")?.title.clone();
    let db = Flow::open_in(home.path().into())?;
    let scope = Scope::Node {
        project: repo.path().into(),
        workflow: dir.clone(),
        run_id: None,
        node_id: "step1".into(),
    };
    let ask = |id, text: &str| {
        let message = Message {
            role: Speaker::User,
            content: text.into(),
            proposal_json: None,
        };
        db.append_message(id, &message)
    };
    let id = db.create_conversation(&scope, "", None, None, None)?.id;
    ask(id, "第一句话")?;
    assert_eq!(db.conversation(id)?.title, title);
    assert_eq!(db.conversations(None)?[0].title, title);
    assert_eq!(db.subject(&scope).context("缺少节点")?.workflow, "demo");
    // What an older version saved as the title of the same conversation.
    db.rename_conversation(id, "第一句话")?;
    assert_eq!(db.conversation(id)?.title, title);
    db.rename_conversation(id, "我起的名字")?;
    assert_eq!(db.conversation(id)?.title, "我起的名字");
    // A definition that is gone leaves the node ID.
    let other = db.create_conversation(&scope, "", None, None, None)?.id;
    std::fs::remove_dir_all(&dir)?;
    assert_eq!(db.conversation(other)?.title, "step1");
    Ok(())
}

#[test]
fn layout_is_merged_entry_by_entry_and_a_damaged_file_is_left_alone() -> Result<()> {
    use super::layout;
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    assert!(layout::load(dir)?.is_empty());
    layout::update(dir, &[("a".into(), None)].into())?;
    assert!(!dir.join("layout.json").exists());
    layout::update(dir, &[("a".into(), Some([0, 86])), ("b".into(), Some([-5, 7]))].into())?;
    layout::update(dir, &[("b".into(), None), ("c".into(), Some([1, 2]))].into())?;
    layout::rename(dir, "c", "d")?;
    layout::copy(dir, "a", "e")?;
    assert_eq!(
        layout::load(dir)?,
        [("a".into(), [0, 86]), ("d".into(), [1, 2]), ("e".into(), [24, 110])].into()
    );
    let file = dir.join("layout.json");
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&file)?)?["nodes"]["a"],
        json!({"x":0,"y":86})
    );
    for damaged in ["{", r#"{"version":2,"nodes":{}}"#] {
        fs::write(&file, damaged)?;
        assert!(layout::load(dir).is_err());
        assert!(layout::update(dir, &[("a".into(), Some([1, 1]))].into()).is_err());
        assert_eq!(fs::read_to_string(&file)?, damaged);
    }
    layout::clear(dir)?;
    layout::clear(dir)?;
    assert!(!file.exists());
    Ok(())
}

#[test]
fn drawn_lines_and_default_nodes_keep_the_graph_sound() -> Result<()> {
    use super::{Kind, Link};
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let mut workflow = load(
        dir,
        json!([
            {"id":"a","title":"方案","kind":"agent","gives":{"result":"方案"}},
            {"id":"b","title":"确认","kind":"human","reads":["a.result"]},
            {"id":"c","title":"实现","kind":"agent","reads":["a.result"],"gives":{"result":"结果"}},
        ]),
    )?;
    assert_eq!(workflow.link(dir, "b", "c")?, Link::Data);
    assert!(workflow.node("c")?.reads.contains(&"b.constraints".into()));
    for (from, to, why) in [("a", "a", "自己"), ("a", "b", "已经连到")] {
        let refused = workflow.link(dir, from, to).unwrap_err().to_string();
        assert!(refused.contains(why), "{refused}");
    }
    assert_eq!(workflow.link(dir, "c", "a")?, Link::Return);
    let refused = workflow.link(dir, "c", "b").unwrap_err().to_string();
    assert!(refused.contains("成环"), "{refused}");

    // A body file already in the folder keeps its name from a new node.
    std::fs::write(dir.join("nodes/agent.md"), "用户的文件")?;
    // Without a default agent a new node takes another's, but not its tier.
    let mut json = serde_json::to_value(&workflow)?;
    json.as_object_mut().context("定义")?.remove("agent");
    json["nodes"][0]["agent"] = serde_json::json!({"executor":"auto",
        "model":"openai-codex/gpt-5.4","effort":"medium","service_tier":"fast"});
    workflow = serde_json::from_value(json)?;
    assert_eq!(workflow.add_default_node(dir, Kind::Agent)?, "agent2");
    let new = serde_json::to_value(workflow.node("agent2")?)?;
    assert_eq!(new["agent"]["model"], "openai-codex/gpt-5.4");
    assert!(new["agent"].get("service_tier").is_none(), "{new}");
    assert_eq!(workflow.add_default_node(dir, Kind::Human)?, "confirm");
    Ok(())
}

#[test]
fn unfinished_parts_are_told_apart_from_a_broken_graph() -> Result<()> {
    use super::{Kind, Node, OnFail};
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let original = load(
        dir,
        json!([
            {"id":"a","title":"方案","kind":"agent","gives":{"result":"方案"}},
            {"id":"b","title":"实现","kind":"agent","reads":["a.result"],"gives":{"result":"结果"}},
        ]),
    )?;
    let mut draft = original.clone();
    draft.add_node(Node::new("run-it", "运行命令", Kind::Command), "运行\n".into())?;
    let issues = draft.issues(dir);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].node.as_deref(), Some("run-it"));
    assert!(!issues[0].structural && issues[0].message.contains("要运行的命令"));
    assert!(draft.save_checked(dir, Some(&original)).is_err());

    // A broken graph is refused even while something else is unfinished.
    let back = |goto: &str| {
        Some(OnFail {
            goto: goto.into(),
            max: 1,
            send: Vec::new(),
            keep_best: None,
        })
    };
    let refused = |result: Result<()>, reason: &str| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    };
    refused(draft.clone().connect("b.result", "a", None), "互相依赖");
    refused(draft.clone().connect("a.result", "a", None), "互相依赖");
    refused(draft.clone().set_on_fail("a", back("b")), "上游节点");
    refused(draft.clone().rename_node("a", "B"), "已存在");
    refused(draft.clone().rename_node("a", "有空格 "), "只能用字母");
    refused(draft.clone().rename_node("a", "run"), "只能用字母");
    refused(draft.clone().copy_node("a", "b"), "已存在");
    draft.set_on_fail("b", back("a"))?;
    // Taking away the dependency strands the return edge.
    refused(draft.clone().disconnect("a", "b", None), "上游节点");
    Ok(())
}

#[test]
fn a_save_never_takes_over_a_body_file_it_did_not_write() -> Result<()> {
    use super::{Kind, Node, Workflow};
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let original = load(dir, json!([{"id":"plan","title":"方案","kind":"human"}]))?;
    let stray = dir.join("nodes/mine.md");
    fs::write(&stray, "用户自己的文件")?;
    let manifest = fs::read(dir.join("workflow.json"))?;

    let mut added = original.clone();
    added.add_node(Node::new("mine", "确认", Kind::Human), "确认\n".into())?;
    let mut copied = original.clone();
    copied.copy_node("plan", "mine")?;
    let mut renamed = original.clone();
    renamed.rename_node("plan", "Mine")?;
    for draft in [added, copied, renamed] {
        for before in [Some(&original), None] {
            let error = draft.save_checked(dir, before).unwrap_err().to_string();
            assert!(error.contains("mine.md") || error.contains("Mine.md"), "{error}");
        }
    }
    assert_eq!(fs::read_to_string(&stray)?, "用户自己的文件");
    assert_eq!(fs::read(dir.join("workflow.json"))?, manifest);

    // A change of case is the same file, and a removed node can come back.
    let mut draft = original.clone();
    draft.add_node(Node::new("check", "检查", Kind::Human), "检查\n".into())?;
    draft.save_checked(dir, Some(&original))?;
    let two = Workflow::load(dir)?;
    let mut draft = two.clone();
    draft.rename_node("plan", "Plan")?;
    draft.remove_node("check")?;
    draft.save_checked(dir, Some(&two))?;
    let one = Workflow::load(dir)?;
    two.save_checked(dir, Some(&one))?;
    assert_eq!(Workflow::load(dir)?.nodes.len(), 2);
    Ok(())
}

#[test]
fn removing_a_middle_node_clears_only_the_returns_it_cuts_off() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let step = |id: &str, reads: Value, back: Value| {
        json!({"id":id,"title":id,"kind":"agent","reads":reads,"gives":{"result":"结果"},"on_fail":back})
    };
    let back = |goto: &str, send: Value| json!({"goto":goto,"max":1,"send":send});
    let mut draft = load(
        folder.path(),
        json!([
            step("a", json!([]), Value::Null),
            step("b", json!(["a.result"]), back("a", json!([]))),
            step("c", json!(["b.result"]), back("a", json!(["c.result"]))),
            // Reads `a` directly as well, so it keeps its way back.
            step("d", json!(["b.result", "a.result"]), back("a", json!([]))),
            step("e", json!(["b.result", "a.result"]), back("e", json!(["a.result"]))),
        ]),
    )?;
    let removal = draft.remove_node("b")?;
    assert_eq!(removal.cleared_back_edges, ["c"]);
    assert_eq!(removal.affected, ["c", "d", "e"]);
    assert!(draft.node("c")?.on_fail.is_none());
    assert_eq!(draft.node("d")?.on_fail.as_ref().context("回边")?.goto, "a");
    assert_eq!(
        draft.node("e")?.on_fail.as_ref().context("回边")?.send,
        ["a.result"]
    );
    Ok(())
}

#[test]
fn renaming_copying_and_removing_keep_references_and_files_in_step() -> Result<()> {
    use super::{Kind, Node, NodeEdit, Role, Workflow};
    let project = tempfile::tempdir()?;
    let dir = project.path().join("workflows/demo");
    let original = load(
        &dir,
        json!([
            {"id":"make","title":"实现","kind":"agent","gives":{"message":"提交说明","verdict":{"choices":["ok"],"about":"结论"}},"pass":{"verdict":"ok"},"end":{"when":"verdict","is":["ok"],"reason":"message"}},
            {"id":"commit","title":"提交","kind":"command","run":["commit"],"reads":["make.message","make.verdict"],
             "on_fail":{"goto":"make","max":1,"send":["make.message","commit.log"]}},
        ]),
    )?;
    Role::create(project.path(), Role::template("audit", "审计", "按要求审计\n"))?;
    fs::write(dir.join("nodes/notes.md"), "用户自己的文件")?;

    let mut draft = original.clone();
    let none = BTreeMap::new;
    draft.add_role_node(
        project.path(),
        "audit",
        None,
        "audit@1.0.0",
        none(),
        none(),
        None,
    )?;
    assert!(draft.issues(&dir)[0].message.contains("缺少必填输入绑定：requirement"));
    let error = draft.save_checked(&dir, Some(&original)).unwrap_err();
    assert!(error.to_string().contains("缺少必填输入绑定"));
    draft.edit_node_full(
        "audit",
        NodeEdit {
            bind: Some([("requirement".into(), "make.message".into())].into()),
            ..Default::default()
        },
    )?;
    assert!(draft.issues(&dir).is_empty());
    draft.save_checked(&dir, Some(&original))?;

    let original = Workflow::load(&dir)?;
    let mut draft = original.clone();
    draft.rename_node("make", "build")?;
    draft.rename_output("build", "message", "summary")?;
    draft.rename_output("build", "verdict", "result")?;
    assert!(draft.rename_output("build", "summary", "changes").is_err());
    draft.save_checked(&dir, Some(&original))?;
    let saved = Workflow::load(&dir)?;
    let commit = saved.node("commit")?;
    assert_eq!(commit.reads, ["build.summary", "build.result"]);
    let back = commit.on_fail.as_ref().context("回边")?;
    assert_eq!(back.goto, "build");
    assert_eq!(back.send, ["build.summary", "commit.log"]);
    assert_eq!(saved.commands["commit"][3], "{build.summary}");
    assert_eq!(saved.node("build")?.pass["result"], "ok");
    let end = saved.node("build")?.end.as_ref().context("结束条件")?;
    assert_eq!((end.when.as_str(), end.reason.as_str()), ("result", "summary"));
    assert_eq!(saved.node("audit")?.bind["requirement"], "build.summary");
    assert_eq!(saved.node("audit")?.reads, ["build.summary"]);
    assert_eq!(saved.bodies["build"], "做事");
    assert!(dir.join("nodes/build.md").is_file());
    assert!(!dir.join("nodes/make.md").exists());

    let original = saved;
    let mut draft = original.clone();
    draft.copy_node("commit", "again")?;
    draft.save_checked(&dir, Some(&original))?;
    let copied = Workflow::load(&dir)?;
    assert_eq!(copied.node("again")?.reads, ["build.summary", "build.result"]);
    assert_eq!(
        copied.node("again")?.on_fail.as_ref().context("回边")?.send,
        ["build.summary", "again.log"]
    );

    let mut draft = copied.clone();
    draft.remove_node("again")?;
    // Only the case of an ID changes: its file stays.
    draft.rename_node("commit", "Commit")?;
    draft.add_node(Node::new("check", "确认", Kind::Human), "确认\n".into())?;
    draft.edit_node_full(
        "build",
        NodeEdit {
            reads: Some(Vec::new()),
            files: Some(vec!["README.md".into()]),
            timeout_minutes: Some(Some(5)),
            default_agent: true,
            ..Default::default()
        },
    )?;
    draft.save_checked(&dir, Some(&copied))?;
    let saved = Workflow::load(&dir)?;
    let build = saved.node("build")?;
    assert!(build.reads.is_empty());
    assert_eq!(build.files, ["README.md"]);
    assert_eq!(build.timeout_minutes, Some(5));
    assert!(!dir.join("nodes/again.md").exists());
    assert_eq!(saved.bodies["Commit"], "做事");
    assert_eq!(fs::read_to_string(dir.join("nodes/notes.md"))?, "用户自己的文件");
    Ok(())
}

#[test]
fn a_service_tier_follows_its_model_and_is_not_written_when_following() -> Result<()> {
    use super::{Agent, chat_tier};
    let folder = tempfile::tempdir()?;
    let dir = folder.path();
    let gpt = "openai-codex/gpt-6.2-sol";
    let claude = "anthropic/claude-opus-5-5";
    let node = json!({"id":"a","title":"实现","kind":"agent","gives":{"result":"结果"},
        "agent":{"executor":"codex","model":gpt,"effort":"medium","service_tier":"follow"}});
    let original = load(dir, json!([node]))?;
    let written = |w: &Workflow| -> Result<String> {
        w.save_checked(dir, None)?;
        Ok(fs::read_to_string(dir.join("workflow.json"))?)
    };
    assert!(!written(&original)?.contains("service_tier"));

    let mut draft = original.clone();
    draft.set_service_tier("a", "fast")?;
    assert!(written(&draft)?.contains(r#""service_tier": "fast""#));
    draft.edit_node("a", None, Some("openai-codex/gpt-6.3-astra"), None)?;
    assert_eq!(draft.agent(draft.node("a")?)?.service_tier, "fast");
    draft.edit_node("a", None, Some(claude), None)?;
    assert!(!written(&draft)?.contains("service_tier"));
    let error = draft.set_service_tier("a", "standard").unwrap_err();
    assert!(error.to_string().contains("只有 Codex"), "{error}");
    assert!(draft.set_service_tier("a", "turbo").is_err());

    let agent = Agent {
        executor: "auto".into(),
        model: gpt.into(),
        effort: "medium".into(),
        service_tier: "fast".into(),
    };
    let node = Some(&agent);
    // The node's tier, until the conversation or the turn says otherwise.
    assert_eq!(chat_tier(node, ("", ""), gpt, None), "fast");
    assert_eq!(chat_tier(node, ("", "follow"), gpt, None), "follow");
    assert_eq!(chat_tier(node, ("", "standard"), gpt, None), "standard");
    assert_eq!(chat_tier(node, ("", "standard"), gpt, Some("follow")), "follow");
    // A saved tier belongs to the model it was picked with.
    assert_eq!(chat_tier(node, (claude, "standard"), gpt, None), "fast");
    assert_eq!(chat_tier(node, ("", "standard"), claude, None), "follow");
    assert_eq!(chat_tier(None, ("", ""), gpt, None), "follow");
    assert_eq!(chat_tier(node, ("", ""), claude, Some("fast")), "fast");
    Ok(())
}

#[test]
fn conversations_saved_before_service_tiers_are_upgraded() -> Result<()> {
    use super::{Flow, Scope};
    let home = tempfile::tempdir()?;
    let scope = Scope::Architect {
        project: home.path().into(),
    };
    let db = Flow::open_in(home.path().into())?;
    let id = db
        .create_conversation(&scope, "旧对话", Some("openai-codex/gpt-6.2-sol"), Some("low"), None)?
        .id;
    drop(db);
    rusqlite::Connection::open(home.path().join("flow.sqlite"))?
        .execute_batch("ALTER TABLE conversations DROP COLUMN service_tier")?;
    let db = Flow::open_in(home.path().into())?;
    let old = db.conversation(id)?;
    assert_eq!(
        (old.title.as_str(), old.effort.as_str(), old.service_tier.as_str()),
        ("旧对话", "low", "")
    );
    let new = db.create_conversation(&scope, "", None, None, Some("fast"))?;
    assert_eq!(new.service_tier, "fast");
    Ok(())
}

#[test]
fn an_old_single_override_becomes_a_version_and_still_applies() -> Result<()> {
    use super::Flow;
    use super::store::*;
    let home = tempfile::tempdir()?;
    let path = home.path();
    let db = Store::open(path)?;
    db.add_run(1, "old", path, path, "task", "base", "branch")?;
    db.set_run(1, RunStatus::Done, None)?;
    drop(db);
    let snapshot = path.join("runs/1/workflow");
    let workflow = load(
        &snapshot,
        json!([{"id":"a","title":"A","kind":"human"}]),
    )?;
    let mut view = workflow.view();
    view.workflow.nodes[0].title = "改过".into();
    // As an older Weft keeps it.
    let old = |view: &super::WorkflowView| -> Result<()> {
        let db = rusqlite::Connection::open(path.join("flow.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE run_definitions(run INTEGER PRIMARY KEY REFERENCES runs(id),view_json TEXT NOT NULL);",
        )?;
        db.execute(
            "INSERT INTO run_definitions VALUES(1,?)",
            [serde_json::to_string(view)?],
        )?;
        Ok(())
    };
    old(&view)?;
    // Two processes opening at once move it only once.
    std::thread::scope(|scope| {
        let opening = [(); 2].map(|_| scope.spawn(|| Flow::open_in(path.into()).map(drop)));
        opening.map(|t| t.join().unwrap()).into_iter().collect::<Result<Vec<_>>>()
    })?;
    let flow = Flow::open_in(path.into())?;
    assert_eq!(flow.workflow(1)?.nodes[0].title, "改过");
    assert_eq!(flow.definition(1, 1)?.nodes[0].title, "A");
    assert_eq!(flow.revisions(1)?.len(), 1);
    assert_eq!(flow.plan_version(1)?, 2);
    drop(flow);

    view.workflow.nodes[0].title = "又改".into();
    old(&view)?;
    let flow = Flow::open_in(path.into())?;
    assert_eq!(flow.workflow(1)?.nodes[0].title, "又改");
    assert_eq!(flow.plan_version(1)?, 3);
    Ok(())
}

#[test]
fn a_command_hands_over_pictures_it_writes_under_its_own_name() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("workflow.json"),
        json!({"format":1,"name":"图","commands":{"shoot":["shot","{check.shot}"]},
            "nodes":[{"id":"check","title":"检查","kind":"command","run":["shoot"],
                "gives":{"shot":{"image":"截图"}}}]})
        .to_string(),
    )?;
    fs::create_dir_all(dir.path().join("nodes"))?;
    fs::write(dir.path().join("nodes/check.md"), "做事")?;
    let mut checked = Workflow::load(dir.path())?;
    checked.copy_node("check", "again")?;
    checked.validate()?;
    let copied = &checked.node("again")?.run[0];
    assert_eq!(checked.commands[copied], ["shot", "{again.shot}"]);
    checked.rename_output("check", "shot", "screen")?;
    assert_eq!(checked.commands["shoot"], ["shot", "{check.screen}"]);
    checked.rename_node("check", "look")?;
    assert_eq!(checked.commands["shoot"], ["shot", "{look.screen}"]);
    checked.validate()?;

    let error = load(dir.path(), json!([
        {"id":"check","title":"检查","kind":"command","run":["commit"],
         "gives":{"note":"说明","log":{"image":"日志图"}}},
        {"id":"ask","title":"问","kind":"human","gives":{"shot":{"image":"图"}}},
        {"id":"make","title":"做","kind":"agent","gives":{"art":{"image":"画"}},"pass":{"art":"x"}},
    ]))
    .err()
    .context("应当被拒绝")?
    .to_string();
    for why in ["命令节点只能交出图片", "产出不能叫 log", "人工节点没有 gives", "通过条件不能用图片产出 art"] {
        assert!(error.contains(why), "缺 {why}：{error}");
    }
    Ok(())
}

#[test]
fn keep_best_goes_by_a_number_the_command_hands_over() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let check = |gives: Value, by: &str| {
        json!({"id":"check","title":"检查","kind":"command","run":["commit"],"gives":gives,
            "on_fail":{"goto":"check","max":1,"keep_best":{"by":by}}})
    };
    let make = json!({"id":"make","title":"做","kind":"agent","gives":{"message":"说明"}});
    fs::write(dir.path().join("check.md"), "")?;
    let mut checked = load(dir.path(), json!([check(json!({"score":{"number":"分"}}), "score")]))
        .err()
        .map(|e| e.to_string())
        .context("命令引用了不在 reads 里的 make.message")?;
    assert!(checked.contains("make.message"), "{checked}");

    checked = load(
        dir.path(),
        json!([
            {"id":"make","title":"做","kind":"agent","gives":{"message":{"number":"分"}},
             "on_fail":{"goto":"make","max":1,"keep_best":{"by":"message"}}},
            check(json!({"shot":{"image":"图"}}), "shot"),
        ]),
    )
    .err()
    .context("应当被拒绝")?
    .to_string();
    for why in ["只有命令节点能交出数值", "message 不是", "shot 不是"] {
        assert!(checked.contains(why), "缺 {why}：{checked}");
    }

    let mut node = check(json!({"score":{"number":"分"}}), "score");
    node["reads"] = json!(["make.message"]);
    let mut workflow = load(dir.path(), json!([make, node]))?;
    workflow.rename_output("check", "score", "points")?;
    let back = workflow.node("check")?.on_fail.as_ref().context("打回")?;
    assert_eq!(back.keep_best.as_ref().context("keep_best")?.by, "points");
    // A line without it is written as before, so older runs still match.
    let plain = load(
        dir.path(),
        json!([make, {"id":"check","title":"检查","kind":"command","reads":["make.message"],
            "run":["commit"],"on_fail":{"goto":"make","max":1}}]),
    )?;
    assert!(!plain.node_text(plain.node("check")?)?.contains("keep_best"));
    Ok(())
}

/// plan lists, make starts the loop, check ends it, done follows.
fn loop_nodes() -> Value {
    json!([
        {"id":"plan","title":"清单","kind":"command","run":["ok"],"gives":{"items":{"list":"物件"}}},
        {"id":"make","title":"做","kind":"agent","reads":["run.item"],"gives":{"message":"说明"}},
        {"id":"check","title":"检查","kind":"command","reads":["make.message"],"run":["ok"],
         "on_fail":{"goto":"make","max":1},"each":{"list":"plan.items","goto":"make"}},
        {"id":"done","title":"收尾","kind":"command","reads":["check.log"],"run":["ok"]},
    ])
}

#[test]
fn a_copy_or_removal_that_strands_the_current_item_says_why() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut original = load(dir.path(), loop_nodes())?;
    // check is in the loop and passes the item to its command.
    original
        .commands
        .insert("use".into(), vec!["echo".into(), "{run.item}".into()]);
    let mut view = original.view();
    let check = view.workflow.nodes.iter_mut().find(|n| n.id == "check");
    let check = check.context("check")?;
    check.run = vec!["use".into()];
    check.reads.push("run.item".into());
    let original = view.into_workflow()?;

    let error = original.clone().copy_node("check", "again").unwrap_err().to_string();
    for why in ["复制件在循环外", "读不到当前项", "use"] {
        assert!(error.contains(why), "缺 {why}：{error}");
    }
    // The middle, the list and, for a step before it, the end of the loop.
    for gone in ["make", "plan"] {
        let error = original.clone().remove_node(gone).unwrap_err().to_string();
        for why in ["逐项循环断开", "还在用当前项", "「检查」"] {
            assert!(error.contains(why), "{gone} 缺 {why}：{error}");
        }
    }
    let mut nodes = json!(original.view().workflow.nodes);
    nodes[1] = json!({"id":"make","title":"做","kind":"command","reads":["run.item"],"run":["use"]});
    nodes[2]["run"] = json!(["ok"]);
    nodes[2]["reads"] = json!(["make.log"]);
    let mut view = original.view();
    view.workflow.nodes = serde_json::from_value(nodes)?;
    view.bodies = original.view().bodies;
    let ends = view.into_workflow()?;
    let error = ends.clone().remove_node("check").unwrap_err().to_string();
    assert!(error.contains("「做」"), "{error}");
    Ok(())
}

#[test]
fn loops_that_cannot_work_are_refused_with_the_reason() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let checked = load(dir.path(), loop_nodes())?;
    let order: Vec<_> = checked.order().iter().map(|n| n.id.as_str()).collect();
    assert_eq!(order, ["plan", "make", "check", "done"]);
    // A source written after the loop still comes before all of it.
    let mut nodes = loop_nodes();
    nodes[2]["reads"] = json!(["make.message", "ref.log"]);
    nodes.as_array_mut().context("nodes")?.push(
        json!({"id":"ref","title":"参考","kind":"command","run":["ok"]}),
    );
    let late = load(dir.path(), nodes)?;
    let order: Vec<_> = late.order().iter().map(|n| n.id.as_str()).collect();
    assert_eq!(order, ["plan", "ref", "make", "check", "done"]);

    let refused = |edit: &dyn Fn(&mut Value)| -> Result<String> {
        let mut nodes = loop_nodes();
        edit(&mut nodes);
        Ok(load(dir.path(), nodes).err().context("应当被拒绝")?.to_string())
    };
    for (why, error) in [
        ("不能嵌套或交叉", refused(&|n| {
            n[1]["each"] = json!({"list":"plan.items","goto":"make"});
        })?),
        ("不能打回到循环外的 plan", refused(&|n| n[2]["on_fail"]["goto"] = json!("plan"))?),
        ("不能打回到循环里的 make", refused(&|n| {
            n[3]["on_fail"] = json!({"goto":"make","max":1});
        })?),
        ("只有逐项循环体里的步骤能读", refused(&|n| {
            n[3]["reads"] = json!(["check.log", "run.item"]);
        })?),
        ("它要读 run.item", refused(&|n| n[1]["reads"] = json!(["plan.items"]))?),
        ("不能来自循环体", refused(&|n| {
            n[2]["each"]["goto"] = json!("plan");
            n[1]["reads"] = json!(["run.item", "plan.log"]);
        })?),
        ("要是清单类产出", refused(&|n| n[2]["each"]["list"] = json!("plan.log"))?),
        ("不能用清单产出", refused(&|n| {
            n[0] = json!({"id":"plan","title":"清单","kind":"agent","gives":{"items":{"list":"物件"}},
                "pass":{"items":"x"}});
        })?),
    ] {
        assert!(error.contains(why), "缺 {why}：{error}");
    }
    Ok(())
}

#[test]
fn edits_keep_a_loop_in_step_or_take_it_away_whole() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let original = load(dir.path(), loop_nodes())?;
    let end = |w: &Workflow, id: &str| -> Result<(String, String)> {
        let each = w.node(id)?.each.clone().context("each")?;
        Ok((each.list, each.goto))
    };
    let mut edited = original.clone();
    edited.rename_node("make", "build")?;
    edited.rename_node("plan", "list")?;
    edited.rename_output("list", "items", "things")?;
    assert_eq!(end(&edited, "check")?, ("list.things".into(), "build".into()));
    edited.validate()?;

    let mut edited = original.clone();
    edited.copy_node("check", "check2")?;
    edited.copy_node("make", "make2")?;
    assert!(edited.node("check2")?.each.is_none() && edited.node("check2")?.on_fail.is_none());
    assert!(edited.node("make2")?.reads.is_empty());
    assert_eq!(end(&edited, "check")?, ("plan.items".into(), "make".into()));
    edited.validate()?;

    for gone in ["plan", "make"] {
        let mut edited = original.clone();
        let removal = edited.remove_node(gone)?;
        assert!(edited.node("check")?.each.is_none(), "{gone}");
        assert!(removal.affected.contains(&"check".into()), "{gone}");
        assert!(edited.nodes.iter().all(|n| !n.reads.contains(&"run.item".into())));
    }
    let mut edited = original.clone();
    edited.remove_node("done")?;
    assert!(edited.node("check")?.each.is_some());
    let error = edited.disconnect("plan", "make", None).unwrap_err();
    assert!(error.to_string().contains("逐项清单"), "{error}");
    // A node outside loops is written as before, so older runs still match.
    assert!(!original.node_text(original.node("done")?)?.contains("each"));
    Ok(())
}
