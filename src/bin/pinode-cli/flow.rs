use super::{Output, exact, node_id, parse_command_args, positionals};
use anyhow::{Context, Result, bail};
use pinode::flow::{self, Flow, RunStatus, Step, tail};
use serde_json::{Value, json};
use std::{ffi::OsString, fmt::Write, fs, path::Path};

const PREVIEW_BYTES: usize = 2000;
/// Exit code for a run that now needs the user.
const WAITING: u8 = 3;

pub fn run(args: &[OsString]) -> Result<Output> {
    let Some((name, rest)) = args.split_first() else {
        bail!("请查看 pinode-cli --help 中的 flow 用法");
    };
    match name.to_str() {
        Some("check") => {
            let [workflow] = positionals(rest, "flow check WORKFLOW")?;
            let workflow = flow::check(Path::new(workflow))?;
            let nodes: Vec<_> = workflow.order().iter().map(|n| &n.id).collect();
            Ok(Output::new(
                json!({"name": workflow.name, "nodes": nodes}),
                format!("{} · 定义没有问题 · {} 个节点", workflow.name, nodes.len()),
            ))
        }
        Some("start") => {
            let usage = "flow start WORKFLOW --product PATH --requirement FILE";
            let (positional, [product, requirement]) =
                parse_command_args(rest, ["--product", "--requirement"])?;
            let [workflow] = exact(positional, usage)?;
            let flow = Flow::open()?;
            let id = flow.start(
                Path::new(workflow),
                Path::new(product.context("缺少 --product")?),
                Path::new(requirement.context("缺少 --requirement")?),
                &|text| eprintln!("{text}"),
            )?;
            finished(&flow, id)
        }
        Some("list") => {
            let [] = positionals(rest, "flow list")?;
            let runs = Flow::open()?.runs()?;
            let mut text = String::new();
            for run in &runs {
                let _ = writeln!(
                    text,
                    "#{} {} · {} · {} · {}",
                    run.id,
                    state(run),
                    run.name,
                    run.requirement,
                    run.updated
                );
            }
            if runs.is_empty() {
                text.push_str("还没有运行");
            }
            Ok(Output::new(json!({"runs": runs}), text))
        }
        Some("show") => {
            let flow = Flow::open()?;
            match rest {
                [run] => show(&flow, node_id(run)?),
                [run, node] => {
                    show_node(&flow, node_id(run)?, node.to_str().context("节点名有误")?)
                }
                _ => bail!("用法  pinode-cli flow show RUN [NODE]"),
            }
        }
        _ => bail!("请查看 pinode-cli --help 中的 flow 用法"),
    }
}

/// The state of a run that this command has just executed.
fn finished(flow: &Flow, id: i64) -> Result<Output> {
    let mut output = show(flow, id)?;
    if flow.run(id)?.status == RunStatus::Waiting {
        output.code = WAITING;
    }
    Ok(output)
}

fn state(run: &flow::Run) -> String {
    match run.wait {
        Some(wait) => format!("{}（{}）", run.status.as_str(), wait.as_str()),
        None => run.status.as_str().into(),
    }
}

fn show(flow: &Flow, id: i64) -> Result<Output> {
    let run = flow.run(id)?;
    let steps = flow.steps(id)?;
    let workflow = flow.workflow(id)?;
    let total = flow::cost(&steps);
    let mut text = format!(
        "#{id} {} · {}\n需求 {}\n产品 {} · 分支 {}\n副本 {}\n",
        state(&run),
        run.name,
        run.requirement,
        run.product,
        run.branch,
        flow.product(id).display()
    );
    let mut nodes = Vec::new();
    for (node, step) in flow::progress(&workflow, &steps) {
        let _ = match step {
            Some(step) => writeln!(
                text,
                "  {} {} · 第 {} 次 · {} {}",
                node.id,
                node.title,
                step.attempt,
                step.status.as_str(),
                note(step)
            ),
            None => writeln!(text, "  {} {} · 未运行", node.id, node.title),
        };
        nodes.push(json!({
            "id": node.id, "title": node.title, "kind": node.kind, "latest": step,
        }));
    }
    let _ = write!(text, "用量折算 ${total:.4}（按 API 价，不等于实际扣费）");
    Ok(Output::new(
        json!({"run": run, "worktree": flow.product(id), "nodes": nodes, "cost": total}),
        text,
    ))
}

fn note(step: &Step) -> &str {
    if step.reason.is_empty() {
        &step.activity
    } else {
        &step.reason
    }
}

fn show_node(flow: &Flow, run: i64, node: &str) -> Result<Output> {
    let workflow = flow.workflow(run)?;
    let node = workflow.node(node)?;
    let mut text = format!("{} {}\n", node.id, node.title);
    let mut shown = Vec::new();
    for step in flow.steps(run)?.iter().filter(|s| s.node == node.id) {
        let dir = flow.step_dir(run, step.id);
        let _ = writeln!(
            text,
            "\n第 {} 次 · {} · {} {}\n开始 {} · 结束 {}\n目录 {}",
            step.attempt,
            step.trigger.as_str(),
            step.status.as_str(),
            note(step),
            step.started,
            step.finished.as_deref().unwrap_or("—"),
            dir.display()
        );
        if step.usage["cost"].is_number() {
            let _ = writeln!(text, "用量 {}", step.usage);
        }
        for call in step.denied.as_array().into_iter().flatten() {
            let _ = writeln!(text, "被拦 {}", call.as_str().unwrap_or_default());
        }
        let inputs = flow.inputs(step.id)?;
        for input in &inputs {
            let _ = writeln!(text, "输入 {} · {}", input.name, input.path.display());
        }
        let mut outputs = Vec::new();
        for output in flow.outputs(step.id)? {
            let content = fs::read(&output.path)?;
            let content = String::from_utf8_lossy(&content);
            let content = content.trim_end();
            let preview = tail(content, PREVIEW_BYTES);
            let cut = if preview.len() < content.len() {
                "（只显示结尾）\n"
            } else {
                ""
            };
            let _ = writeln!(
                text,
                "产出 {} · {}\n{cut}{preview}",
                output.name,
                output.path.display()
            );
            outputs.push(json!({
                "name": output.name, "path": output.path, "text": preview,
                "truncated": !cut.is_empty(),
            }));
        }
        let mut value: Value = json!(step);
        value["dir"] = json!(dir);
        value["inputs"] = json!(inputs);
        value["outputs"] = json!(outputs);
        shown.push(value);
    }
    if shown.is_empty() {
        text.push_str("还没有运行");
    }
    Ok(Output::new(json!({"id": node.id, "steps": shown}), text))
}
