//! Everything an agent node is told. There is no other channel: no chat
//! history and no rules from outside the workflow.

use super::{
    definition::{Node, Workflow},
    store::Input,
};
use anyhow::{Context, Result};
use std::{fmt::Write, fs, path::Path};

const CONTENT_LIMIT: usize = 30_000;

/// `with_worker` says the node's agent has a worker to hand jobs to.
pub fn system(node: &Node, with_worker: bool) -> String {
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
    if with_worker {
        text.push_str(
            "- 需要思考和决策的事自己做。定好具体要写的代码或要查的资料后，用 dispatch 交给工人。\n\
             - 工人看不到你的上下文，task 要写全目标、涉及的文件、完成标准，以及要不要改文件、要用哪些命令。\n\
             - 工人一次只做一件事，做完把结果交回给你。他没做成时，你会收到原因，由你决定重派还是自己做。\n",
        );
    }
    text.push_str("- 完成后调用 deliver 交出全部产出。没有交付就等于没有完成。\n");
    text
}

/// What a worker is told. It sees only the job it is handed.
pub fn worker_system<'a>(writes: bool, commands: impl Iterator<Item = &'a str>) -> String {
    let mut text = String::from(
        "你是工人，只做交给你的这一件事。\n\n\
         - 当前目录是产品代码的一份独立副本。\n\
         - 只依据任务给出的内容和当前目录里的内容工作。\n",
    );
    text.push_str(if writes {
        "- 可以读、搜索和修改当前目录里的文件。\n"
    } else {
        "- 可以读和搜索当前目录里的文件，不能修改。\n"
    });
    let commands: Vec<_> = commands.collect();
    if commands.is_empty() {
        text.push_str("- 没有可以运行的命令。\n");
    } else {
        let _ = writeln!(
            text,
            "- 可以用 run_command 运行这些命令：{}。",
            commands.join("、")
        );
    }
    text.push_str(
        "- 做完调用 deliver，在 result 里写做了什么、结果如何、遇到的问题。做不成就如实写原因。\n",
    );
    text
}

/// `notices` say why this is not the node's first attempt.
pub fn task(
    workflow: &Workflow,
    node: &Node,
    product: &Path,
    inputs: &[Input],
    notices: &[String],
) -> Result<String> {
    let mut text = workflow.instructions(node)?;
    text.push_str("\n# 输入\n");
    for input in inputs.iter().filter(|i| !i.feedback) {
        material(&mut text, "input", &input.name, &input.path)?;
    }
    if !node.files.is_empty() {
        text.push_str("\n# 产品文件\n");
        for name in &node.files {
            material(&mut text, "file", name, &product.join(name))?;
        }
    }
    if !notices.is_empty() {
        let _ = writeln!(text, "\n# 这次为什么重做\n\n{}", notices.join("\n"));
        for input in inputs.iter().filter(|i| i.feedback) {
            material(&mut text, "feedback", &input.name, &input.path)?;
        }
    }
    Ok(text)
}

fn material(text: &mut String, tag: &str, name: &str, path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    let _ = writeln!(
        text,
        "\n<{tag} name=\"{name}\" path=\"{}\">",
        path.display()
    );
    let content = content.trim_end();
    let tail = tail(content, CONTENT_LIMIT);
    if tail.len() < content.len() {
        text.push_str("（太长，只放结尾。完整内容按 path 读取）\n");
    }
    text.push_str(if tail.is_empty() { "（空）" } else { tail });
    let _ = writeln!(text, "\n</{tag}>");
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
