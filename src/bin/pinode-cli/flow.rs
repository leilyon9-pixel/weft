use super::{Output, exact, node_id, parse_command_args, positionals, utf8};
use anyhow::{Context, Result, bail};
use pinode::flow::{self, Flow, RunStatus, Step, Wait, tail};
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
            let (positional, [product]) = parse_command_args(rest, ["--product"])?;
            let [workflow] = exact(positional, "flow check WORKFLOW [--product PATH]")?;
            let workflow = flow::check(Path::new(workflow), product.map(Path::new))?;
            let nodes: Vec<_> = workflow.order().iter().map(|n| &n.id).collect();
            let scope = match product {
                Some(_) => "可以开始运行",
                None => "没有问题。加 --product 再查产品仓库的条件",
            };
            Ok(Output::new(
                json!({"name": workflow.name, "nodes": nodes}),
                format!("{} · {} 个节点 · {scope}", workflow.name, nodes.len()),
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
                &progress,
            )?;
            finished(&flow, id)
        }
        Some("decide") => {
            let usage = "flow decide RUN pass|reject [--note TEXT]";
            let (positional, [note]) = parse_command_args(rest, ["--note"])?;
            let [run, verdict] = exact(positional, usage)?;
            let pass = match verdict.to_str() {
                Some("pass") => true,
                Some("reject") => false,
                _ => bail!("用法  pinode-cli {usage}"),
            };
            let note = note.map(utf8).transpose()?.unwrap_or_default();
            let id = node_id(run)?;
            let flow = Flow::open()?;
            flow.decide(id, pass, note, &progress)?;
            finished(&flow, id)
        }
        Some("resume") => {
            const EXTRA: &str = "--allow-extra-usage";
            let usage = "flow resume RUN [--more N] [--allow-extra-usage]";
            let (extra, rest): (Vec<_>, Vec<_>) = rest.iter().cloned().partition(|a| a == EXTRA);
            let (positional, [more]) = parse_command_args(&rest, ["--more"])?;
            let [run] = exact(positional, usage)?;
            let more = more
                .map(|n| utf8(n)?.parse().context("--more 需要正整数"))
                .transpose()?;
            let id = node_id(run)?;
            let flow = Flow::open()?;
            flow.resume(id, more, !extra.is_empty(), &progress)?;
            finished(&flow, id)
        }
        Some("stop") => {
            let [run] = positionals(rest, "flow stop RUN")?;
            let id = node_id(run)?;
            let flow = Flow::open()?;
            flow.stop(id)?;
            let run = flow.run(id)?;
            let text = match run.status {
                RunStatus::Stopped => "已停止",
                _ => "已请求停止，正在执行的节点随即结束",
            };
            Ok(Output::new(json!({"run": run}), format!("#{id} {text}")))
        }
        Some("todo") => {
            let [] = positionals(rest, "flow todo")?;
            let flow = Flow::open()?;
            let mut items = Vec::new();
            let mut text = String::new();
            for run in flow.runs()? {
                if let Some((item, line)) = pending(&flow, &run)? {
                    items.push(item);
                    text.push_str(&line);
                }
            }
            if items.is_empty() {
                text.push_str("没有等你处理的事");
            }
            Ok(Output::new(json!({"items": items}), text))
        }
        Some("list") => {
            let [] = positionals(rest, "flow list")?;
            let flow = Flow::open()?;
            let mut text = String::new();
            let mut items = Vec::new();
            for run in flow.runs()? {
                let total = flow::total(&flow.steps(run.id)?);
                let _ = writeln!(
                    text,
                    "#{} {} · {} · {} · {} · 用量 {} · 费用 ${:.4}",
                    run.id,
                    state(&run),
                    run.name,
                    run.requirement,
                    run.updated,
                    grouped(total.tokens()),
                    total.cost
                );
                let mut item = serde_json::to_value(&run)?;
                item["usage"] = json!({
                    "input": total.input,
                    "output": total.output,
                    "cache_read": total.cache_read,
                    "cache_write": total.cache_write,
                    "total": total.tokens(),
                });
                item["cost"] = json!(total.cost);
                items.push(item);
            }
            if items.is_empty() {
                text.push_str("还没有运行");
            }
            Ok(Output::new(json!({"runs": items}), text))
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

fn progress(text: &str) {
    eprintln!("{text}");
}

/// The state of a run that this command has just executed.
fn finished(flow: &Flow, id: i64) -> Result<Output> {
    let mut output = show(flow, id)?;
    let run = flow.run(id)?;
    output.code = match run.status {
        RunStatus::Done => 0,
        RunStatus::Waiting => WAITING,
        RunStatus::Running | RunStatus::Stopped => 1,
    };
    if let Some((_, text)) = pending(flow, &run)? {
        let _ = write!(output.text, "\n\n{text}");
    }
    Ok(output)
}

/// What a waiting run needs from the user, and the command that gives it.
fn pending(flow: &Flow, run: &flow::Run) -> Result<Option<(Value, String)>> {
    let Some(wait) = run.wait else {
        return Ok(None);
    };
    let id = run.id;
    let action = match wait {
        Wait::Confirm => format!("flow decide {id} pass|reject --note TEXT"),
        Wait::Exhausted => format!("flow resume {id} --more N"),
        Wait::Failed | Wait::Interrupted => format!("处理原因后 flow resume {id}"),
        Wait::ExtraUsage => {
            format!("等套餐额度恢复后 flow resume {id}，或加 --allow-extra-usage 允许额外扣费")
        }
    };
    let steps = flow.steps(id)?;
    let step = steps.last();
    let reason = step.map_or("", |s| s.reason.as_str());
    let node = step.map_or("", |s| s.node.as_str());
    let mut text = format!(
        "#{id} {} · {} · {node} {reason}\n  {action}\n",
        wait.as_str(),
        run.requirement
    );
    let materials = match step {
        Some(step) if wait == Wait::Confirm => flow.inputs(step.id)?,
        _ => vec![],
    };
    for input in &materials {
        let _ = writeln!(text, "  看 {} · {}", input.name, input.path.display());
    }
    let item = json!({
        "run": id, "wait": wait, "requirement": run.requirement, "node": node,
        "reason": reason, "action": action, "materials": materials,
    });
    Ok(Some((item, text)))
}

fn state(run: &flow::Run) -> String {
    match run.wait {
        Some(wait) => format!("{}（{}）", run.status.as_str(), wait.as_str()),
        None => run.status.as_str().into(),
    }
}

fn usage_line(total: &flow::Total) -> String {
    format!("{} 个 token · ${:.4}", grouped(total.tokens()), total.cost)
}

/// A count with thousands separators, such as `1,234,567`.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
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
        let _ = write!(text, "  {} {} · ", node.id, node.title);
        let _ = match step {
            Some(step) => write!(
                text,
                "第 {} 次 · {} {}",
                step.attempt,
                step.status.as_str(),
                note(step)
            ),
            None => write!(text, "未运行"),
        };
        let loops = flow::loops(node, &steps);
        if let Some((used, allowed)) = loops {
            let _ = write!(text, " · 回边 {used} / {allowed}");
        }
        text.push('\n');
        nodes.push(json!({
            "id": node.id, "title": node.title, "kind": node.kind, "latest": step,
            "loops": loops.map(|(used, allowed)| json!({"used": used, "allowed": allowed})),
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
            let (own, workers) = flow::split(&step.usage);
            let _ = writeln!(text, "用量 {}", usage_line(&own));
            for (number, (model, worker)) in workers.iter().enumerate() {
                let _ = writeln!(
                    text,
                    "  工人 {} · {model} · {}",
                    number + 1,
                    usage_line(worker)
                );
            }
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
