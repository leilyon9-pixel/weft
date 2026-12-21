//! Everything an agent node is told. There is no other channel: no chat
//! history and no rules from outside the workflow.

use super::{
    definition::{CONSTRAINTS, Node, Workflow},
    store::{Input, Step},
};
use anyhow::{Context, Result};
use std::{fmt::Write, fs, path::Path};

const CONTENT_LIMIT: usize = 30_000;

pub fn system(node: &Node) -> String {
    let mut text = format!(
        "你执行一条工作流中的一个节点：{}。\n\n\
         - 当前目录是产品代码的一份独立副本。\n\
         - 只依据任务给出的材料和当前目录里的内容工作。\n",
        node.title
    );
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

/// `notices` say why this is not the node's first attempt.
pub fn task(
    workflow: &Workflow,
    node: &Node,
    product: &Path,
    inputs: &[Input],
    steps: &[Step],
    notices: &[String],
) -> Result<String> {
    let mut text = workflow.instructions(node)?;
    text.push_str("\n# 输入\n");
    for input in inputs.iter().filter(|i| !i.feedback) {
        let from = source_label(input, steps);
        let fp = short_fingerprint(&input.fingerprint);
        input_material(&mut text, "input", &input.name, &from, fp, &input.path)?;
    }
    if !node.files.is_empty() {
        text.push_str("\n# 产品文件\n");
        for name in &node.files {
            file_material(&mut text, name, &product.join(name))?;
        }
    }
    if !notices.is_empty() {
        let _ = writeln!(text, "\n# 这次为什么重做\n\n{}", notices.join("\n"));
        for input in inputs.iter().filter(|i| i.feedback) {
            let from = source_label(input, steps);
            let fp = short_fingerprint(&input.fingerprint);
            input_material(&mut text, "feedback", &input.name, &from, fp, &input.path)?;
        }
    }
    Ok(text)
}

fn input_material(
    text: &mut String,
    tag: &str,
    name: &str,
    from: &str,
    fingerprint: &str,
    path: &Path,
) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    let _ = writeln!(
        text,
        "\n<{tag} name=\"{name}\" from=\"{from}\" fingerprint=\"{fingerprint}\" path=\"{}\">",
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

fn file_material(text: &mut String, name: &str, path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    let _ = writeln!(text, "\n<file name=\"{name}\" path=\"{}\">", path.display());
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
