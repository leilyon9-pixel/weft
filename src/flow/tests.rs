use super::{Step, StepStatus, Trigger, Workflow, agent, split, total};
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
fn a_worker_needs_a_valid_model_and_node_agents_replace_the_whole_default() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let node = |agent: Value| json!({"id":"make","title":"做","kind":"agent","gives":{"text":"内容"},"agent":agent});
    let error = load(
        dir.path(),
        json!([node(json!({
            "executor":"pi","model":"anthropic/claude-opus-5-5","effort":"medium",
            "worker":{"model":"sonnet","effort":"huge"},
        }))]),
    )
    .err()
    .context("写错的工人应被拒绝")?
    .to_string();
    for expected in ["工人：模型需要写成 提供方/模型", "工人：强度只能是"] {
        assert!(error.contains(expected), "缺少“{expected}”：\n{error}");
    }

    let workflow = load(
        dir.path(),
        json!([node(json!({
            "executor":"pi","model":"anthropic/claude-opus-5-5","effort":"medium",
            "worker":{"model":"anthropic/claude-sonnet-5-5","effort":"medium"},
        }))]),
    )?;
    let worker = workflow.agent(workflow.node("make")?)?.worker.as_ref();
    assert_eq!(
        worker.map(|w| w.model.as_str()),
        Some("anthropic/claude-sonnet-5-5")
    );
    // A node that writes its own agent without a worker has none.
    let workflow = load(
        dir.path(),
        json!([node(
            json!({"executor":"pi","model":"anthropic/claude-opus-5-5","effort":"medium"})
        )]),
    )?;
    assert!(workflow.agent(workflow.node("make")?)?.worker.is_none());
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
fn a_steps_figures_split_into_the_agent_and_its_workers() {
    let usage = json!({
        "input": 300, "output": 30, "cache_read": 0, "cache_write": 0, "cost": 0.5,
        "workers": [
            {"model":"a/b","input":100,"output":10,"cache_read":0,"cache_write":0,"cost":0.125},
            {"model":"a/c","input":50,"output":5,"cache_read":0,"cache_write":0,"cost":0.125},
        ],
    });
    let (own, workers) = split(&usage);
    assert_eq!((own.input, own.output, own.cost), (150, 15, 0.25));
    assert_eq!(workers.len(), 2);
    assert_eq!(workers[1].0, "a/c");
    // Steps without workers, or without figures, have only the agent's own.
    let (own, workers) = split(&json!({}));
    assert_eq!(own.tokens(), 0);
    assert!(workers.is_empty());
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
        model: &setup.model,
        effort: &setup.effort,
        worker: None,
        writes: false,
        schema: agent::schema(node),
        product: dir.path(),
        dir: dir.path(),
        system: "系统",
        prompt: "任务",
        commands: BTreeMap::new(),
        env: &BTreeMap::new(),
        readable: vec![],
        allow_extra_usage: false,
        limit: Limit {
            cancel: Arc::new(AtomicBool::new(false)),
            timeout: Duration::from_secs(60),
        },
    };
    for broken in ["throw new Error('坏了')", "export default function () {}"] {
        assert!(agent::start(&job, &["read"], broken).is_err());
    }
    Ok(())
}
