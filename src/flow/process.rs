//! What the model did on the way to a reply: the events a turn keeps, made
//! from the executors' events, and the lines the desktop and the CLI show.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

const DETAIL_CHARS: usize = 4000;

/// One line of a turn's process.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Activity {
    /// What the model said between its tool calls.
    Note { text: String },
    Tool {
        label: String,
        /// What it was given and what came back.
        detail: String,
        failed: bool,
    },
}

impl Activity {
    pub fn line(&self) -> &str {
        match self {
            Self::Note { text } => text,
            Self::Tool { label, .. } => label,
        }
    }
}

pub fn summary(process: &[Activity]) -> String {
    let tools = process
        .iter()
        .filter(|a| matches!(a, Activity::Tool { .. }))
        .count();
    format!("用了 {tools} 次工具")
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(DETAIL_CHARS) {
        Some((end, _)) => format!("{}\n…（已截断）", &text[..end]),
        None => text.to_owned(),
    }
}

/// A string as it is, a list of text blocks joined, anything else as JSON.
fn readable(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(blocks) if blocks.iter().all(|b| b["text"].is_string()) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// Paths inside `root` are shown relative to it.
fn relative(text: &str, root: &Path) -> String {
    let slashed = text.replace('\\', "/");
    let mut root = root.to_string_lossy().replace('\\', "/");
    root.truncate(root.trim_end_matches('/').len());
    root.push('/');
    match slashed.get(..root.len()) {
        Some(head) if head.eq_ignore_ascii_case(&root) => slashed[root.len()..].to_owned(),
        _ => text.to_owned(),
    }
}

/// A command without the shell Codex wraps it in.
fn unwrapped(command: &str) -> &str {
    let inner = [" -Command ", " -lc "]
        .iter()
        .find_map(|flag| command.split_once(flag).map(|(_, rest)| rest));
    let Some(inner) = inner else { return command };
    ['\'', '"']
        .iter()
        .find_map(|&q| inner.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(inner)
}

fn label(tool: &str, args: &Value, root: &Path) -> String {
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args[*key].as_str())
            .unwrap_or_default()
    };
    const PATHS: &[&str] = &["file_path", "path", "Path", "AbsolutePath", "DirectoryPath"];
    let (verb, target) = match tool.to_ascii_lowercase().as_str() {
        "read" | "view_file" => ("读取", relative(first(PATHS), root)),
        "edit" | "multiedit" | "notebookedit" => ("修改", relative(first(PATHS), root)),
        "write" => ("写入", relative(first(PATHS), root)),
        "file_change" => {
            let paths = args
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["path"].as_str())
                .map(|p| relative(p, root))
                .collect::<Vec<_>>();
            ("修改", paths.join("、"))
        }
        "bash" | "powershell" | "command_execution" | "run_command" => (
            "运行",
            unwrapped(first(&["command", "CommandLine", "name"])).to_owned(),
        ),
        "grep" | "grep_search" => ("搜索", first(&["pattern", "Query"]).to_owned()),
        "glob" | "find" => ("查找", first(&["pattern", "Pattern"]).to_owned()),
        "ls" | "list_dir" => ("列出", relative(first(PATHS), root)),
        "webfetch" => ("打开", first(&["url"]).to_owned()),
        "websearch" | "web_search" => ("搜索网页", first(&["query"]).to_owned()),
        "agent" | "task" => ("子代理", first(&["description"]).to_owned()),
        _ => (tool, first(&["file_path", "path", "command", "query"]).to_owned()),
    };
    let target = target.lines().next().unwrap_or_default();
    format!("{verb} {target}").trim_end().to_owned()
}

/// The event a turn keeps for an executor's event, if it keeps one. The tools
/// that only deliver the reply are not part of the process.
pub(super) fn record(kind: &str, payload: &Value, root: &Path) -> Option<(&'static str, Value)> {
    let tool = payload["toolName"].as_str().unwrap_or_default();
    if matches!(
        tool,
        "StructuredOutput" | "reply" | "propose_node" | "propose_workflow"
    ) {
        return None;
    }
    match kind {
        "text_delta" => Some(("text", json!({"delta": payload["delta"]}))),
        "tool_start" => Some((
            "tool",
            json!({
                "id": payload["toolCallId"],
                "label": label(tool, &payload["args"], root),
                "detail": clip(&readable(&payload["args"])),
            }),
        )),
        // Codex reports a file change only once it is made.
        "tool_end" if tool == "file_change" => Some((
            "tool",
            json!({
                "id": payload["toolCallId"],
                "label": label(tool, &payload["result"], root),
                "detail": clip(&readable(&payload["result"])),
                "failed": payload["isError"] == true,
            }),
        )),
        "tool_end" => {
            let result = &payload["result"];
            let content = result.get("content").unwrap_or(result);
            Some((
                "result",
                json!({
                    "id": payload["toolCallId"],
                    "failed": payload["isError"] == true,
                    "detail": clip(&readable(content)),
                }),
            ))
        }
        _ => None,
    }
}

/// A CLI that answers with JSON also says that JSON as text.
fn is_delivery(text: &str) -> bool {
    let text = text.trim_start().trim_start_matches("```json").trim_start();
    text.starts_with('{') && text.contains("\"action\"")
}

/// The lines of a turn from its stored events. Once `replied`, what was said
/// after the last tool call is the reply itself and is left out.
pub(super) fn activities(events: &[(String, Value)], replied: bool) -> Vec<Activity> {
    let mut lines = Vec::new();
    let mut calls: Vec<(&Value, usize)> = Vec::new();
    for (kind, payload) in events {
        let field = |key: &str| payload[key].as_str().unwrap_or_default().to_owned();
        match kind.as_str() {
            "text" => lines.push(Activity::Note {
                text: field("delta"),
            }),
            "tool" => {
                calls.push((&payload["id"], lines.len()));
                lines.push(Activity::Tool {
                    label: field("label"),
                    detail: field("detail"),
                    failed: payload["failed"] == true,
                });
            }
            "result" => {
                if let Some(&(_, at)) = calls.iter().rev().find(|(id, _)| **id == payload["id"])
                    && let Activity::Tool { detail, failed, .. } = &mut lines[at]
                {
                    *failed = payload["failed"] == true;
                    let result = field("detail");
                    if !result.is_empty() {
                        detail.push_str("\n\n");
                        detail.push_str(&result);
                    }
                }
            }
            _ => {}
        }
    }
    lines.retain(|line| match line {
        Activity::Note { text } => !text.trim().is_empty() && !is_delivery(text),
        Activity::Tool { .. } => true,
    });
    if replied {
        while matches!(lines.last(), Some(Activity::Note { .. })) {
            lines.pop();
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executor_events_become_lines_without_the_delivery() {
        let root = Path::new("C:/work/app");
        let events: Vec<_> = [
            ("text_delta", json!({"delta":"先看入口。"})),
            (
                "tool_start",
                json!({"toolCallId":"1","toolName":"Read","args":{"file_path":"C:\\work\\app\\src\\main.rs"}}),
            ),
            (
                "tool_end",
                json!({"toolCallId":"1","toolName":"tool","result":{"content":"fn main() {}"}}),
            ),
            (
                "tool_start",
                json!({"toolCallId":"2","toolName":"command_execution",
                    "args":{"command":"\"C:\\\\pwsh.exe\" -Command 'cargo test'"}}),
            ),
            (
                "tool_end",
                json!({"toolCallId":"2","toolName":"command_execution","isError":true,"result":{"content":[{"type":"text","text":"失败"}]}}),
            ),
            (
                "tool_start",
                json!({"toolCallId":"3","toolName":"StructuredOutput","args":{}}),
            ),
            (
                "tool_end",
                json!({"toolCallId":"3","toolName":"tool","result":{"content":"ok"}}),
            ),
            ("text_delta", json!({"delta":"改完了。"})),
        ]
        .iter()
        .filter_map(|(kind, payload)| record(kind, payload, root))
        .map(|(kind, payload)| (kind.to_owned(), payload))
        .collect();
        let running = activities(&events, false);
        assert_eq!(
            running.iter().map(Activity::line).collect::<Vec<_>>(),
            ["先看入口。", "读取 src/main.rs", "运行 cargo test", "改完了。"]
        );
        assert!(matches!(&running[2], Activity::Tool { failed: true, detail, .. } if detail.contains("失败")));
        let done = activities(&events, true);
        assert_eq!(done.len(), 3);
        assert_eq!(summary(&done), "用了 2 次工具");
    }
}
