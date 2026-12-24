//! A step's events as they are read: consecutive chunks are one passage and a
//! call and its result are one line. SQLite keeps every event.
use super::*;
use egui::Ui;
use serde_json::Value;
use weft::flow::{
    self, Activity, CHANGES, Flow, Input, Output, Step, StepEvent, StepStatus, WorkflowView,
};
use std::io::{Read, Seek, SeekFrom};

struct Item {
    seq: i64,
    time: String,
    label: String,
    kind: String,
    text: String,
    failed: bool,
    /// The call's id and its line, for a tool call.
    call: Option<(Value, Activity)>,
    /// The call hands over the step's outputs.
    delivery: bool,
}

#[derive(Default)]
pub(super) struct Inspection {
    pub node: String,
    pub pinned: Option<i64>,
    pub step: Option<i64>,
    pub count: usize,
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
    pub confirm_rerun: bool,
    pub progress: progress::StepProgress,
    items: Vec<Item>,
    seq: i64,
    live_log: Option<PathBuf>,
    tail: String,
    /// The product copy the run works in, which paths are shown relative to.
    root: PathBuf,
    /// Set when what comes next starts a new passage.
    broken: bool,
}

impl Inspection {
    pub fn sync(
        &mut self,
        db: Option<&Flow>,
        run: Option<i64>,
        node: Option<&str>,
        view: Option<&WorkflowView>,
        steps: &[Step],
    ) -> Result<()> {
        let (Some(id), Some(view)) = (node, view) else {
            *self = Self::default();
            return Ok(());
        };
        if self.node != id {
            view.workflow.node(id)?;
            *self = Self {
                node: id.into(),
                ..Default::default()
            };
        }
        let Some(db) = db else { return Ok(()) };
        if let Some(run) = run {
            self.root = db.product(run);
        }
        let selected = steps
            .iter()
            .rev()
            .find(|s| s.node == id && self.pinned.map_or(!s.superseded, |p| p == s.id));
        if self.step != selected.map(|s| s.id) {
            self.seq = 0;
            self.items.clear();
            self.count = 0;
            self.outputs.clear();
            self.inputs.clear();
            self.live_log = None;
            self.tail.clear();
            self.confirm_rerun = false;
            self.broken = false;
            self.progress = Default::default();
            self.step = selected.map(|s| s.id);
            if let Some(step) = self.step {
                self.inputs = db.inputs(step)?;
            }
        }
        let Some(step) = selected else { return Ok(()) };
        for e in db.events(step.id, self.seq)? {
            self.append(e);
        }
        if let Some(run) = run {
            self.progress
                .update(db, run, step, view.workflow.node(id).ok())?;
        }
        if step.status != StepStatus::Running || self.outputs.is_empty() {
            self.outputs = db.outputs(step.id)?;
        }
        self.tail.clear();
        if step.status == StepStatus::Running
            && let Some(path) = &self.live_log
            && let Ok(mut file) = std::fs::File::open(path)
        {
            let mut bytes = Vec::new();
            let start = file.metadata()?.len().saturating_sub(4096);
            file.seek(SeekFrom::Start(start))?;
            file.take(4096).read_to_end(&mut bytes)?;
            self.tail = String::from_utf8_lossy(&bytes).into_owned();
        }
        Ok(())
    }

    fn append(&mut self, e: StepEvent) {
        self.seq = e.seq;
        self.count += 1;
        let p = &e.payload;
        let field = |key: &str| p[key].as_str().unwrap_or("");
        let files = || {
            let named = p["files"].as_array().into_iter().flatten();
            named
                .filter_map(Value::as_str)
                .map(|file| format!("- {file}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let failed = e.kind == "error"
            || p["status"] == "中断"
            || p["status"] == "不通过"
            || p["stopReason"] == "error";
        let mut call = None;
        let mut delivery = false;
        // The task list is shown apart, but what is said around it stays apart.
        if e.kind == "tasks" {
            self.broken = true;
            return;
        }
        let broken = std::mem::take(&mut self.broken);
        let (label, text) = match e.kind.as_str() {
            "text_delta" | "thinking_delta" => {
                if let Some(last) = self.items.last_mut()
                    && last.kind == e.kind
                    && !broken
                {
                    last.text.push_str(field("delta"));
                    return;
                }
                let label = if e.kind == "thinking_delta" {
                    "思考摘要"
                } else {
                    ""
                };
                (label.into(), field("delta").to_owned())
            }
            "tool_start" | "tool_end" => {
                let Some((kind, told)) = flow::tool_event(&e.kind, p, &self.root) else {
                    return;
                };
                if kind == "result" {
                    let made = self.items.iter_mut().rev().filter_map(|i| i.call.as_mut());
                    for (id, line) in made {
                        if *id == told["id"] {
                            line.finish(&told);
                            break;
                        }
                    }
                    return;
                }
                let part = |key: &str| told[key].as_str().unwrap_or_default().to_owned();
                delivery = told["delivery"] == true;
                call = Some((
                    told["id"].clone(),
                    Activity::Tool {
                        label: part("label"),
                        detail: part("detail"),
                        failed: told["failed"] == true,
                    },
                ));
                Default::default()
            }
            // What a running tool has so far is replaced by its result.
            "tool_update" => return,
            // Only there for going on with a step that was cut off.
            "session" => return,
            // Only worth a line if the reply went wrong.
            "message_end" if field("error").is_empty() && !failed => return,
            "message_end" => ("模型回复出错".into(), field("error").into()),
            "step_start" => (
                match field("trigger") {
                    "回边" => "打回后重做",
                    "前进" => "开始",
                    other => other,
                }
                .into(),
                String::new(),
            ),
            "step_end" => (field("status").into(), field("reason").into()),
            "command_start" => {
                self.live_log = Some(PathBuf::from(field("log")));
                (format!("执行命令 · {}", field("name")), String::new())
            }
            "unexpected_changes" => ("这一步本不该改代码，改动已保留".into(), files()),
            "command_end" => (format!("命令结束 · 退出码 {}", p["code"]), field("error").into()),
            "notice" => ("提示".into(), field("message").into()),
            "error" => ("中断".into(), field("message").into()),
            "review_start" => ("复核计划".into(), String::new()),
            "review_end" => {
                let version = p["version"]
                    .as_i64()
                    .map_or_else(String::new, |v| format!(" · 计划 v{v}"));
                (
                    format!("复核结论 · {}{version}", field("verdict")),
                    field("reason").into(),
                )
            }
            "run_end" => (
                format!("结束运行 · {}", field("conclusion")),
                field("reason").into(),
            ),
            "item" => (
                format!("第 {}/{} 项", p["index"], p["total"]),
                field("text").into(),
            ),
            "restored" => (
                format!("分数变差，代码已还原到第 {} 次开始前", p["attempt"]),
                String::new(),
            ),
            "mixed" => ("还原没做完，运行副本新旧混合".into(), String::new()),
            "mended" => ("运行副本已补做还原".into(), String::new()),
            "review_reverted" => ("已撤销复核对代码的改动".into(), files()),
            "committed" => ("手动提交到运行分支，继续运行时退回".into(), field("commit").into()),
            other => (other.to_owned(), String::new()),
        };
        self.items.push(Item {
            seq: e.seq,
            time: e.created.get(11..19).unwrap_or_default().into(),
            label,
            kind: e.kind,
            text,
            failed,
            call,
            delivery,
        });
    }

    /// The lines worth reading. A delivery that went through is left out, and so
    /// is the closing object that says what the step's outputs already show.
    fn shown(&self) -> impl Iterator<Item = &Item> {
        let delivered = self.outputs.iter().any(|o| o.name != CHANGES);
        let last = self.items.iter().rposition(|i| i.kind == "text_delta");
        self.items
            .iter()
            .enumerate()
            .filter(move |(at, item)| {
                if item.delivery {
                    return matches!(&item.call, Some((_, Activity::Tool { failed: true, .. })));
                }
                if item.kind != "text_delta" {
                    return true;
                }
                let text = item.text.trim();
                let repeats = Some(*at) == last
                    // A step that gives nothing delivers an empty object.
                    && (text == "{}" || delivered && flow::is_structured(text));
                !text.is_empty() && !repeats
            })
            .map(|(_, item)| item)
    }

    pub fn render(&self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        if self.items.is_empty() {
            ui.weak("还没有执行记录");
        }
        let mut last = None;
        for item in self.shown() {
            let center = super::inspector::entry(ui, t, |ui| {
                ui.set_width(ui.available_width());
                let time = RichText::new(&item.time).size(11.).color(t.fg3);
                if let Some((_, Activity::Tool {
                    label,
                    detail,
                    failed,
                })) = &item.call
                {
                    let color = if *failed { t.fail } else { t.fg };
                    let id = egui::Id::new(("step_call", self.step, item.seq));
                    let open = ui
                        .horizontal_top(|ui| {
                            ui.label(time);
                            super::chat::fold(ui, id, label, color, *failed)
                        })
                        .inner;
                    if open && !detail.is_empty() {
                        code_block(ui, (self.step, item.seq), detail);
                    }
                    return;
                }
                if !item.label.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        let color = if item.failed { t.fail } else { t.strong };
                        ui.label(RichText::new(&item.label).size(12.).color(color));
                        ui.label(time);
                    });
                }
                if !item.text.is_empty() {
                    prose_block(ui, (self.step, item.seq), &item.text);
                }
                ui.add_space(5.);
            });
            if let Some(y) = last {
                ui.painter()
                    .vline(center.x, y..=center.y - 5., Stroke::new(1.0_f32, t.groove));
            }
            last = Some(center.y + 5.);
        }
        if !self.tail.is_empty() {
            ui.label(title(t, "命令输出 · 末尾", 12.));
            code_block(ui, self.step, &self.tail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn inspect(events: Vec<(&str, Value)>) -> Inspection {
        let mut inspection = Inspection {
            root: "C:/work/app".into(),
            ..Default::default()
        };
        for (i, (kind, payload)) in events.into_iter().enumerate() {
            let seq = i as i64 + 1;
            inspection.append(StepEvent {
                id: seq,
                step: 1,
                seq,
                kind: kind.into(),
                payload,
                created: "2026-01-01 10:11:12".into(),
            });
        }
        inspection
    }

    fn call(id: &str, tool: &str, args: Value) -> (&'static str, Value) {
        (
            "tool_start",
            json!({"toolCallId":id,"toolName":tool,"args":args}),
        )
    }

    fn answer(id: &str, tool: &str, failed: bool, content: Value) -> (&'static str, Value) {
        (
            "tool_end",
            json!({"toolCallId":id,"toolName":tool,"isError":failed,"result":{"content":content}}),
        )
    }

    /// Every shown line, and what opening it would show.
    fn read(inspection: &Inspection) -> Vec<(String, String, bool)> {
        inspection
            .shown()
            .map(|item| match &item.call {
                Some((
                    _,
                    Activity::Tool {
                        label,
                        detail,
                        failed,
                    },
                )) => (label.clone(), detail.clone(), *failed),
                _ => (item.label.clone(), item.text.clone(), item.failed),
            })
            .collect()
    }

    #[test]
    fn chunks_group_by_kind_and_a_result_joins_its_call() {
        let inspection = inspect(vec![
            ("thinking_delta", json!({"delta":"摘要"})),
            ("text_delta", json!({"delta":"开始"})),
            ("text_delta", json!({"delta":"检查"})),
            call("1", "read", json!({"path":"README.md"})),
            ("text_delta", json!({"delta":"检查中"})),
            ("text_delta", json!({"delta":"检查完毕"})),
            answer("1", "read", false, json!("内容")),
            ("message_end", json!({})),
        ]);
        assert_eq!((inspection.count, inspection.seq), (8, 8));
        let lines = read(&inspection);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[1].1, "开始检查");
        assert_eq!(lines[2].0, "读取 README.md");
        assert_eq!(lines[2].1, "path: README.md\n\n内容");
        assert_eq!(lines[3].1, "检查中检查完毕");
    }

    #[test]
    fn calls_read_as_one_line_each_for_claude_and_codex() {
        let data = "/9j/4AAQSkZJRgABAQ".repeat(20);
        let inspection = inspect(vec![
            // Claude: results come back under the name "tool".
            call("a", "Read", json!({"file_path":"C:\\work\\app\\src\\main.rs"})),
            answer("a", "tool", false, json!("fn main() {}")),
            call("b", "Bash", json!({"command":"cargo test","description":"跑测试"})),
            answer(
                "b",
                "tool",
                true,
                json!("Exit code 101\n断言没有通过\n其余输出"),
            ),
            call("c", "Read", json!({"file_path":"C:/work/app/shot.png"})),
            answer(
                "c",
                "tool",
                false,
                json!([{"type":"image","source":{"type":"base64","data":data}}]),
            ),
            // Codex: a wrapped command, and a change reported once made.
            call(
                "d",
                "command_execution",
                json!({"command":"\"C:\\\\pwsh.exe\" -Command 'git status'"}),
            ),
            answer(
                "d",
                "command_execution",
                false,
                json!([{"type":"text","text":"干净"}]),
            ),
            (
                "tool_end",
                json!({"toolCallId":"e","toolName":"file_change","isError":false,
                    "result":[{"path":"C:/work/app/a.rs","kind":"update"}]}),
            ),
        ]);
        let lines = read(&inspection);
        assert_eq!(
            lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(),
            [
                "读取 src/main.rs",
                "运行 跑测试 — 断言没有通过",
                "读取 shot.png",
                "运行 git status",
                "修改 a.rs",
            ]
        );
        assert_eq!(
            lines.iter().map(|l| l.2).collect::<Vec<_>>(),
            [false, true, false, false, false]
        );
        assert!(lines[1].1.contains("command: cargo test"));
        assert!(lines[1].1.ends_with("其余输出"));
        assert!(lines[2].1.ends_with("\n\n图片"), "{}", lines[2].1);
        for (label, detail, _) in &lines {
            for raw in ["{", "\"", "/9j/"] {
                assert!(!label.contains(raw), "{label}");
                assert!(!detail.contains("/9j/"), "{detail}");
            }
        }
    }

    #[test]
    fn a_delivery_shows_only_if_it_failed() {
        let events = |failed| {
            vec![
                ("text_delta", json!({"delta":"{\"note\":\"中途\"}"})),
                call("s", "StructuredOutput", json!({"summary":"好"})),
                answer("s", "tool", failed, json!("缺少字段 summary")),
                ("text_delta", json!({"delta":"{\"summary\":\"好\"}"})),
            ]
        };
        let failed = read(&inspect(events(true)));
        assert_eq!(failed.len(), 3, "{failed:?}");
        assert_eq!(failed[1].0, "交付产出 — 缺少字段 summary");
        assert!(failed[1].2);
        // Nothing was handed over, so the closing reply is all there is to see.
        assert!(failed[2].1.contains("summary"));

        let mut passed = inspect(events(false));
        assert_eq!(read(&passed).len(), 2);
        passed.outputs.push(Output {
            name: "summary".into(),
            path: "summary.md".into(),
            fingerprint: String::new(),
        });
        let lines = read(&passed);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1.contains("中途"));
    }
}
