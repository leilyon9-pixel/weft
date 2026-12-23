//! Coalesce consecutive chunks only for display. SQLite keeps every event.
use super::*;
use egui::Ui;
use weft::flow::{Flow, Input, Output, Step, StepEvent, StepStatus, WorkflowView};
use std::io::{Read, Seek, SeekFrom};

struct Item {
    seq: i64,
    time: String,
    label: String,
    kind: String,
    text: String,
    failed: bool,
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
    items: Vec<Item>,
    seq: i64,
    live_log: Option<PathBuf>,
    tail: String,
}

impl Inspection {
    pub fn sync(
        &mut self,
        db: Option<&Flow>,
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
            self.step = selected.map(|s| s.id);
            if let Some(step) = self.step {
                self.inputs = db.inputs(step)?;
            }
        }
        let Some(step) = selected else { return Ok(()) };
        for e in db.events(step.id, self.seq)? {
            self.append(e);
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
        let tool = field("toolName");
        let pretty = |key: &str| serde_json::to_string_pretty(&p[key]).unwrap_or_default();
        let failed = p["isError"] == true
            || e.kind == "error"
            || p["status"] == "中断"
            || p["status"] == "不通过"
            || p["stopReason"] == "error";
        let (label, text) = match e.kind.as_str() {
            "text_delta" | "thinking_delta" => {
                if let Some(last) = self.items.last_mut()
                    && last.kind == e.kind
                {
                    last.text.push_str(field("delta"));
                    return;
                }
                let label = if e.kind == "thinking_delta" {
                    "思考摘要"
                } else {
                    "回复"
                };
                (label.into(), field("delta").to_owned())
            }
            "tool_start" => (format!("调用 · {tool}"), pretty("args")),
            "tool_update" => (format!("进度 · {tool}"), pretty("partialResult")),
            "tool_end" => (
                format!("{} · {tool}", if failed { "失败" } else { "结果" }),
                pretty("result"),
            ),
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
                ("执行命令".into(), String::new())
            }
            "unexpected_changes" => ("这一步本不该改代码，改动已保留".into(), pretty("files")),
            "command_end" => (format!("命令结束 · 退出码 {}", p["code"]), field("error").into()),
            "message_end" => ("模型回复结束".into(), field("error").into()),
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
            "review_reverted" => ("已撤销复核对代码的改动".into(), pretty("files")),
            _ =>("记录".into(), p.to_string()),
        };
        self.items.push(Item {
            seq: e.seq,
            time: e.created.get(11..19).unwrap_or_default().into(),
            label,
            kind: e.kind,
            text,
            failed,
        });
    }

    pub fn render(&self, ui: &mut Ui, detail: &mut Option<(String, String)>) {
        let t = theme(ui.ctx());
        if self.items.is_empty() {
            ui.weak("还没有执行记录");
        }
        let mut last = None;
        for item in &self.items {
            let center = super::inspector::entry(ui, t, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&item.label).size(12.).color(if item.failed {
                        t.fail
                    } else {
                        t.strong
                    }));
                    ui.label(RichText::new(&item.time).size(11.).color(t.fg3));
                });
                if item.kind.starts_with("tool_") {
                    let preview = item
                        .text
                        .chars()
                        .take(72)
                        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
                        .collect::<String>();
                    if ui
                        .add(
                            egui::Label::new(
                                RichText::new(preview).monospace().size(11.).color(t.fg2),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text("查看完整参数或结果")
                        .clicked()
                        || tag(ui, None, "展开详情").clicked()
                    {
                        *detail = Some((item.label.clone(), item.text.clone()));
                    }
                } else if !item.text.is_empty() {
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
    #[test]
    fn chunks_group_by_kind_and_keep_their_sequence() {
        let mut inspection = Inspection::default();
        for (i, (kind, payload)) in [
            ("thinking_delta", json!({"delta":"摘要"})),
            ("text_delta", json!({"delta":"开始"})),
            ("text_delta", json!({"delta":"检查"})),
            (
                "tool_start",
                json!({"toolName":"read","args":{"path":"README.md"}}),
            ),
            ("text_delta", json!({"delta":"检查中"})),
            ("text_delta", json!({"delta":"检查完毕"})),
            (
                "tool_end",
                json!({"toolName":"read","isError":true,"result":{"content":"失败"}}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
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
        assert_eq!(inspection.count, 7);
        assert_eq!(inspection.seq, 7);
        assert_eq!(inspection.items.len(), 5);
        assert_eq!(inspection.items[1].text, "开始检查");
        assert_eq!(inspection.items[3].text, "检查中检查完毕");
        assert!(inspection.items[4].failed);
        assert!(inspection.items[4].text.contains("失败"));
    }
}
