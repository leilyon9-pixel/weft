//! What the model did on the way to a reply or a step's result: the executors'
//! events told briefly, as the desktop and the CLI show them.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

const DETAIL_CHARS: usize = 4000;
/// How much of a failed call's target and reason share its line.
const TARGET_CHARS: usize = 60;
const REASON_CHARS: usize = 80;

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
    /// Puts what came of a call, as [`tool_event`] told it, into its line. A
    /// failure says why on the line itself.
    pub fn finish(&mut self, result: &Value) {
        let Self::Tool {
            label,
            detail,
            failed,
        } = self
        else {
            return;
        };
        *failed = result["failed"] == true;
        let result = result["detail"].as_str().unwrap_or_default();
        if !result.is_empty() {
            if !detail.is_empty() {
                detail.push_str("\n\n");
            }
            detail.push_str(result);
        }
        if *failed {
            explain(label, result);
        }
    }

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

/// A value as text to read: strings as they are, fields one to a line, and
/// pictures and other encoded files named rather than spelled out.
fn readable(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let parts: Vec<_> = items.iter().map(readable).collect();
            let records = items.iter().any(|item| item.is_object() && item["type"] != "text");
            let gap = if records && parts.iter().any(|p| p.contains('\n')) {
                "\n\n"
            } else {
                "\n"
            };
            parts.join(gap)
        }
        Value::Object(fields) => {
            if value["type"] == "image" {
                return "图片".into();
            }
            if value["source"]["type"] == "base64" {
                return "文件".into();
            }
            if value["type"] == "text"
                && let Some(text) = value["text"].as_str()
            {
                return text.to_owned();
            }
            fields
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| {
                    let value = readable(value);
                    let gap = if value.contains('\n') { "\n" } else { " " };
                    format!("{name}:{gap}{value}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        other => other.to_string(),
    }
}

/// The first `limit` characters, marked if there were more.
fn brief(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Adds to a failed call's line the first thing its result says went wrong.
fn explain(label: &mut String, result: &str) {
    let mut lines = result
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches("<tool_use_error>")
                .trim_end_matches("</tool_use_error>")
        })
        .filter(|line| !line.is_empty());
    let first = lines.next();
    // Claude opens a failed command's output with its exit code alone.
    let reason = match first {
        Some(code) if code.starts_with("Exit code") => lines.next().or(first),
        _ => first,
    };
    if let Some(reason) = reason {
        *label = format!(
            "{} — {}",
            brief(label, TARGET_CHARS),
            brief(reason, REASON_CHARS)
        );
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

/// What a call does, in one line.
pub(crate) fn label(tool: &str, args: &Value, root: &Path) -> String {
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
            match first(&["description"]) {
                "" => unwrapped(first(&["command", "CommandLine", "name"])),
                said => said,
            }
            .to_owned(),
        ),
        "grep" | "grep_search" => ("搜索", first(&["pattern", "Query"]).to_owned()),
        "glob" | "find" => ("查找", first(&["pattern", "Pattern"]).to_owned()),
        "ls" | "list_dir" => ("列出", relative(first(PATHS), root)),
        "webfetch" => ("打开", first(&["url"]).to_owned()),
        "websearch" | "web_search" => ("搜索网页", first(&["query"]).to_owned()),
        "agent" | "task" => ("子代理", first(&["description"]).to_owned()),
        "structuredoutput" | "deliver" => ("交付产出", String::new()),
        _ => (tool, first(&["file_path", "path", "command", "query"]).to_owned()),
    };
    let target = target.lines().next().unwrap_or_default();
    format!("{verb} {target}").trim_end().to_owned()
}

/// A call (`tool`) or what came of it (`result`), from an executor's event. The
/// tools that only deliver a chat's reply are not part of the process. A call
/// that delivers outputs is marked `delivery`: it only matters if it fails.
pub fn tool_event(kind: &str, payload: &Value, root: &Path) -> Option<(&'static str, Value)> {
    let tool = payload["toolName"].as_str().unwrap_or_default();
    if matches!(tool, "reply" | "propose_workflow") {
        return None;
    }
    match kind {
        "tool_start" => Some((
            "tool",
            json!({
                "id": payload["toolCallId"],
                "label": label(tool, &payload["args"], root),
                "detail": readable(&payload["args"]),
                "delivery": matches!(tool, "StructuredOutput" | "deliver"),
            }),
        )),
        // Codex reports a file change only once it is made.
        "tool_end" if tool == "file_change" => {
            let failed = payload["isError"] == true;
            let detail = readable(&payload["result"]);
            let mut label = label(tool, &payload["result"], root);
            if failed {
                explain(&mut label, "没有改成");
            }
            Some((
                "tool",
                json!({
                    "id": payload["toolCallId"],
                    "label": label,
                    "detail": detail,
                    "failed": failed,
                }),
            ))
        }
        "tool_end" => {
            let result = &payload["result"];
            let content = result.get("content").unwrap_or(result);
            Some((
                "result",
                json!({
                    "id": payload["toolCallId"],
                    "failed": payload["isError"] == true,
                    "detail": readable(content),
                }),
            ))
        }
        _ => None,
    }
}

/// The event a turn keeps for an executor's event, if it keeps one.
pub(super) fn record(kind: &str, payload: &Value, root: &Path) -> Option<(&'static str, Value)> {
    if kind == "text_delta" {
        return Some(("text", json!({"delta": payload["delta"]})));
    }
    let (kind, mut kept) = tool_event(kind, payload, root)?;
    // A conversation shows the reply, however it was delivered.
    if kept["delivery"] == true {
        return None;
    }
    kept["detail"] = clip(kept["detail"].as_str().unwrap_or_default()).into();
    Some((kind, kept))
}

/// Whether a reply is only the object a step delivers its outputs in, which the
/// step shows as its outputs.
pub fn is_structured(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_prefix("```json").unwrap_or(text);
    let text = text.strip_suffix("```").unwrap_or(text);
    serde_json::from_str::<serde_json::Map<String, Value>>(text.trim()).is_ok()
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
                {
                    lines[at].finish(payload);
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
            ["先看入口。", "读取 src/main.rs", "运行 cargo test — 失败", "改完了。"]
        );
        assert!(matches!(&running[2], Activity::Tool { failed: true, detail, .. } if detail.contains("失败")));
        let done = activities(&events, true);
        assert_eq!(done.len(), 3);
        assert_eq!(summary(&done), "用了 2 次工具");
    }
}
