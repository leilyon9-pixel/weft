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
            "commands": {"commit": ["git","commit","-F","{make.message}"]},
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
             "on_fail":{"goto":"make","max":1}},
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
        activity: String::new(),
        denied: json!([]),
        usage,
        started: String::new(),
        finished: None,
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
