//! Everything an agent node is told. There is no other channel: no chat
//! history and no rules from outside the workflow.

use super::{
    code::fingerprint,
    definition::{Agent, CONSTRAINTS, Node, Workflow},
    partial::PARTIAL_PREVIEW,
    picture::picture,
    store::{Input, Item, Step},
};
use crate::{
    runner::COMMAND_WAIT,
    runtime::executor::{self, ExecutorKind},
};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;
use std::{borrow::Cow, collections::BTreeMap, fmt::Write, fs, path::Path};

const CONTENT_LIMIT: usize = 30_000;

/// The three isolated layers sent to an agent node.
#[derive(Clone, Debug, Serialize)]
pub struct PromptLayers {
    pub system: String,
    pub role: String,
    pub bindings: String,
    pub task: String,
}

/// `commands` are the node's declared ones by name, as far as they are known.
/// `partial` is where the step keeps its finished parts, if it can be taken up
/// again.
pub fn system_for(
    node: &Node,
    agent: Option<&Agent>,
    commands: &BTreeMap<&str, Vec<String>>,
    partial: Option<&str>,
) -> String {
    let executor = agent.map_or("auto", |a| a.executor.as_str());
    let task_list = match agent.map(|a| executor::resolve(&a.executor, &a.model)) {
        Some(Ok((ExecutorKind::Claude, _))) => Some("TodoWrite"),
        Some(Ok((ExecutorKind::Codex, _))) => Some("update_plan"),
        _ => None,
    };
    let mut text = format!(
        "你执行一条工作流中的一个节点：{}。\n\n\
         - 当前目录是产品代码的一份独立副本。\n\
         - 以任务给出的材料和当前目录里的内容为依据。\n",
        node.title
    );
    if executor != "pi" {
        text.push_str("- 你有完整权限：可以用终端、联网、读写任意路径，也可以用子代理、MCP、技能和插件。\n");
        if node.writes {
            text.push_str("- 这一步要交付代码改动，直接修改当前目录里的文件。\n");
        }
        if !commands.is_empty() {
            text.push_str("- 项目常用命令（在终端里运行，也可以运行别的命令）：\n");
            for (name, argv) in commands {
                let _ = writeln!(text, "  - {name}：{}", json!(argv));
            }
        }
        if let Some(tool) = task_list {
            let _ = writeln!(
                text,
                "- 用户靠任务清单看进展：开工先用 {tool} 列出这一步要交的每样东西，\
                 做完一项就更新一项；换到下一件事时说一句话。"
            );
        }
        let _ = writeln!(
            text,
            "- 每条终端命令都要有时限，一般不超过 {} 分钟。确实要跑更久的，先估好时间并显式设长时限，\
             或放到后台、把输出写进文件，隔一会儿看一次。",
            COMMAND_WAIT.as_secs() / 60
        );
        if let Some(dir) = partial {
            let _ = writeln!(
                text,
                "- 这一步随时可能中断，接手的那次执行只看得到当前目录、任务清单和 {dir}。\
                 每做完一部分，就立刻把结论、数据和写好的产出存成那里的文件，不要攒到最后；\
                 自己写的长脚本也要逐项存结果，重跑时跳过已有的。"
            );
        }
        text.push_str(
            "- 完成后严格按指定的 JSON Schema 输出全部产出字段（不要输出未声明的多余字段）。\n",
        );
        return text;
    }
    text.push_str(if node.writes {
        "- 可以读、搜索和修改当前目录里的文件。\n"
    } else {
        "- 可以读和搜索当前目录里的文件，不能修改。\n"
    });
    if node.commands.is_empty() {
        text.push_str("- 没有可以运行的命令。\n");
    } else {
        let _ = writeln!(
            text,
            "- 可以用 run_command 运行这些命令：{}。",
            node.commands.join("、")
        );
    }
    text.push_str("- 完成后调用 deliver 交出全部产出。没有交付就等于没有完成。\n");
    text
}

/// The declared commands as written, for prompts shown outside a run.
fn declared<'a>(workflow: &'a Workflow, node: &'a Node) -> BTreeMap<&'a str, Vec<String>> {
    node.commands
        .iter()
        .filter_map(|name| Some((name.as_str(), workflow.commands.get(name)?.clone())))
        .collect()
}

pub fn source_label(input: &Input, steps: &[Step]) -> String {
    match input.from_step {
        None => "run".into(),
        Some(step_id) => steps
            .iter()
            .find(|s| s.id == step_id)
            .map(|s| format!("{}#{}", s.node, s.attempt))
            .unwrap_or_else(|| format!("step#{step_id}")),
    }
}

pub fn short_fingerprint(fp: &str) -> &str {
    &fp[..fp.len().min(8)]
}

/// Assembles the three isolated prompt layers for a concrete step execution.
pub fn layers(
    workflow: &Workflow,
    node: &Node,
    product: &Path,
    inputs: &[Input],
    steps: &[Step],
    notices: &[String],
    item: Option<&Item>,
) -> Result<PromptLayers> {
    let role = workflow.instructions(node)?.to_owned();
    let mut bindings = String::new();
    if let Some(item) = item {
        let _ = writeln!(bindings, "\n# 逐项循环\n\n这次只做{}。", item.place());
    }
    bindings.push_str("\n# 输入\n");
    for input in inputs.iter().filter(|i| !i.feedback) {
        let from = source_label(input, steps);
        let fp = short_fingerprint(&input.fingerprint);
        let slot = slot_for_input(node, &input.name);
        append_input_slot(
            &mut bindings,
            "input",
            slot,
            &input.name,
            &from,
            fp,
            &input.path,
        )?;
    }
    if !node.files.is_empty() {
        bindings.push_str("\n# 产品文件与知识来源\n");
        for name in &node.files {
            let slot = slot_for_knowledge(node, name);
            append_file_slot(&mut bindings, slot, name, &product.join(name))?;
        }
    }
    if !notices.is_empty() {
        let _ = writeln!(bindings, "\n# 这次为什么重做\n\n{}", notices.join("\n"));
        for input in inputs.iter().filter(|i| i.feedback) {
            let from = source_label(input, steps);
            let fp = short_fingerprint(&input.fingerprint);
            append_input(
                &mut bindings,
                "feedback",
                &input.name,
                &from,
                fp,
                &input.path,
            )?;
        }
    }
    let task = format!("{role}{bindings}");
    Ok(PromptLayers {
        system: system_for(
            node,
            workflow.agent(node).ok(),
            &declared(workflow, node),
            Some(PARTIAL_PREVIEW),
        ),
        role,
        bindings,
        task,
    })
}

/// Previews the layered prompt directly from a workflow definition without a run.
pub fn preview_definition(
    workflow: &Workflow,
    node: &Node,
    product: Option<&Path>,
) -> Result<PromptLayers> {
    let role = workflow.instructions(node)?.to_owned();
    let mut bindings = String::new();
    bindings.push_str("\n# 输入\n");
    if node.reads.is_empty() {
        bindings.push_str("\n（无上游输入）\n");
    } else {
        for name in &node.reads {
            let slot_attr = slot_for_input(node, name)
                .map(|s| format!(" slot=\"{s}\""))
                .unwrap_or_default();
            let _ = writeln!(
                bindings,
                "\n<input{slot_attr} name=\"{name}\" status=\"未运行（待上游交接）\" />"
            );
        }
    }
    if !node.files.is_empty() {
        bindings.push_str("\n# 产品文件与知识来源\n");
        for name in &node.files {
            let slot = slot_for_knowledge(node, name);
            match product {
                Some(dir) if dir.join(name).exists() => {
                    append_file_slot(&mut bindings, slot, name, &dir.join(name))?;
                }
                _ => {
                    let slot_attr = slot
                        .map(|s| format!(" knowledge=\"{s}\""))
                        .unwrap_or_default();
                    let _ = writeln!(
                        bindings,
                        "\n<file{slot_attr} name=\"{name}\" status=\"将在运行开始时从产品仓库读取\" />"
                    );
                }
            }
        }
    }
    let task = format!("{role}{bindings}");
    Ok(PromptLayers {
        system: system_for(
            node,
            workflow.agent(node).ok(),
            &declared(workflow, node),
            Some(PARTIAL_PREVIEW),
        ),
        role,
        bindings,
        task,
    })
}

/// `notices` say why this is not the node's first attempt.
pub fn task(
    workflow: &Workflow,
    node: &Node,
    product: &Path,
    inputs: &[Input],
    steps: &[Step],
    notices: &[String],
    item: Option<&Item>,
) -> Result<String> {
    Ok(layers(workflow, node, product, inputs, steps, notices, item)?.task)
}

fn slot_for_input<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.bind
        .iter()
        .find(|(_, source)| source.as_str() == name)
        .map(|(slot, _)| slot.as_str())
}

fn slot_for_knowledge<'a>(node: &'a Node, file: &str) -> Option<&'a str> {
    node.knowledge
        .iter()
        .find(|(_, path)| path.as_str() == file)
        .map(|(slot, _)| slot.as_str())
}

/// What of a file goes into a prompt: its text, or for a picture how to see it.
fn body(bytes: &[u8]) -> Cow<'_, str> {
    match picture(bytes) {
        Some(found) => format!(
            "（图片，{}。内容不在这里，用看图工具打开上面 path 的文件查看。）",
            found.mime
        )
        .into(),
        None => String::from_utf8_lossy(bytes),
    }
}

pub(super) fn append_input(
    text: &mut String,
    tag: &str,
    name: &str,
    from: &str,
    fingerprint: &str,
    path: &Path,
) -> Result<()> {
    append_input_slot(text, tag, None, name, from, fingerprint, path)
}

fn append_input_slot(
    text: &mut String,
    tag: &str,
    slot: Option<&str>,
    name: &str,
    from: &str,
    fingerprint: &str,
    path: &Path,
) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let content = body(&bytes);
    let slot_attr = slot.map(|s| format!(" slot=\"{s}\"")).unwrap_or_default();
    let _ = writeln!(
        text,
        "\n<{tag}{slot_attr} name=\"{name}\" from=\"{from}\" fingerprint=\"{fingerprint}\" path=\"{}\">",
        path.display()
    );
    let content = content.trim_end();
    let tail = tail(content, CONTENT_LIMIT);
    if tail.len() < content.len() {
        text.push_str("（太长，只放结尾。完整内容按 path 读取）\n");
    }
    let empty_hint = if name.ends_with(&format!(".{CONSTRAINTS}")) {
        "（本次确认未追加额外约束）"
    } else {
        "（空）"
    };
    text.push_str(if tail.is_empty() { empty_hint } else { tail });
    let _ = writeln!(text, "\n</{tag}>");
    Ok(())
}

pub(super) fn append_file(text: &mut String, name: &str, path: &Path) -> Result<()> {
    append_file_slot(text, None, name, path)
}

fn append_file_slot(
    text: &mut String,
    slot: Option<&str>,
    name: &str,
    path: &Path,
) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let fp = fingerprint(&bytes).unwrap_or_default();
    let short_fp = short_fingerprint(&fp);
    let content = body(&bytes);
    let slot_attr = slot
        .map(|s| format!(" knowledge=\"{s}\""))
        .unwrap_or_default();
    let fp_attr = if short_fp.is_empty() {
        String::new()
    } else {
        format!(" fingerprint=\"{short_fp}\"")
    };
    let _ = writeln!(
        text,
        "\n<file{slot_attr} name=\"{name}\"{fp_attr} path=\"{}\">",
        path.display()
    );
    let content = content.trim_end();
    let tail = tail(content, CONTENT_LIMIT);
    if tail.len() < content.len() {
        text.push_str("（太长，只放结尾。完整内容按 path 读取）\n");
    }
    text.push_str(if tail.is_empty() { "（空）" } else { tail });
    let _ = writeln!(text, "\n</file>");
    Ok(())
}

/// The last `limit` bytes of `text`, cut at a character boundary.
pub fn tail(text: &str, limit: usize) -> &str {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}
