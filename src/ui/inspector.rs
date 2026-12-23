use super::*;
use super::gallery;
use egui::{Sense, Ui};

use super::background::Action;
use anyhow::Context;
use weft::{
    effort,
    flow::{
        CHANGES, COMMENT, CONSTRAINTS, Give, ITEM, Kind, LOG, Node, NodeEdit, REQUIREMENT, RunStatus,
        StepStatus, Wait, Workflow,
    },
};

impl App {
    /// What the chosen node does and how it went, or the run's progress.
    pub(super) fn node_detail(&mut self, ui: &mut Ui) {
        let chosen = self.canvas.selected.is_some();
        // An earlier version: what the node was, and nothing to do with it.
        let old = self.work.shown.is_some();
        if chosen && !old {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(9, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.controls(ui);
                });
            ui.separator();
            self.approval_bar(ui);
        }
        let live = self
            .work
            .active()
            .is_some_and(|r| r.status == RunStatus::Running);
        egui::ScrollArea::vertical()
            .id_salt((
                self.work.run_id,
                self.work.inspect.step,
                &self.work.dir,
                self.canvas.selected,
            ))
            .stick_to_bottom(live)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if !chosen {
                            self.overview(ui);
                        } else if self.work.run_id.is_some() && !old {
                            self.process(ui);
                        } else {
                            if old
                                && let Some(view) = &self.work.view
                                && let Ok(node) = view.workflow.node(&self.work.inspect.node)
                            {
                                ui.label(title(theme(ui.ctx()), &node.title, 14.));
                                ui.add_space(6.);
                            }
                            self.definition(ui);
                        }
                    });
            });
    }

    fn overview(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let Some(view) = &self.work.view else {
            ui.label(title(t, "工作流", 14.));
            ui.weak("从工程的 workflows 目录选择工作流，或打开共享工作流目录。");
            return;
        };
        ui.label(title(t, &view.workflow.name, 15.));
        if let Some(run) = self.work.active() {
            prose_block(ui, run.id, &run.requirement);
            ui.weak(&run.branch);
            if let Some(ending) = &run.ending {
                ui.add_space(6.);
                ui.label(title(t, &format!("结论 · {}", ending.conclusion), 13.));
                prose_block(ui, (run.id, "ending"), &ending.reason);
            }
        } else {
            ui.weak("选择节点查看说明和模型，输入需求开始新运行。");
        }
        ui.add_space(6.);
        let mut pick = None;
        for (node, step) in weft::flow::progress(&view.workflow, &self.work.steps) {
            let status = step.map_or("未运行", |s| s.status.as_str());
            if row(
                ui,
                false,
                Lead::Status(status),
                &node.title,
                Some(status),
                &[],
            )
            .clicked()
            {
                pick = Some(node.id.clone());
            }
        }
        if let Some(id) = pick {
            let result = self.choose_node(&id, false);
            self.report(result);
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        let idle = self.work.run_id.is_some_and(|id| self.run_idle(id));
        let Some(view) = &self.work.view else { return };
        let inspect = &mut self.work.inspect;
        let Ok(node) = view.workflow.node(&inspect.node) else {
            return;
        };
        let mut chat = false;
        let status = self
            .work
            .steps
            .iter()
            .find(|s| Some(s.id) == inspect.step)
            .map(|s| s.status.as_str());
        // One row, to leave the height below: the button keeps its width and
        // the title takes what is left.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let caption = format!("{}  就此节点对话", icon::CHAT_CIRCLE);
                chat = button(ui, &caption, ButtonKind::Secondary).clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let t = theme(ui.ctx());
                    ui.add(egui::Label::new(title(t, &node.title, 14.)).truncate());
                    if let Some(status) = status {
                        ui.weak(status);
                    }
                });
            });
        });
        if chat {
            let id = node.id.clone();
            let result = self.open_node_chat(id);
            self.report(result);
            return;
        }
        let Some(id) = self.work.run_id else { return };
        let mut pinned = inspect.pinned;
        let attempts: Vec<_> = self
            .work
            .steps
            .iter()
            .filter(|s| s.node == node.id)
            .collect();
        let active = attempts.iter().rev().find(|s| !s.superseded).copied();
        let selected = attempts
            .iter()
            .find(|s| Some(s.id) == inspect.step)
            .copied();
        if attempts.len() > 1 || active.is_none() && !attempts.is_empty() {
            egui::ComboBox::from_id_salt("attempt")
                .icon(caret)
                .selected_text(selected.map_or("等待新步骤".into(), |s| {
                    format!(
                        "第 {} 次 · {}{}",
                        s.attempt,
                        s.status.as_str(),
                        if s.superseded { " · 历史" } else { "" }
                    )
                }))
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut pinned, None, "跟随最新步骤");
                    for step in attempts.iter().rev() {
                        ui.selectable_value(
                            &mut pinned,
                            Some(step.id),
                            format!(
                                "第 {} 次 · {} · {}",
                                step.attempt,
                                step.trigger.as_str(),
                                step.status.as_str()
                            ),
                        );
                    }
                });
        }
        if pinned != inspect.pinned {
            inspect.pinned = pinned;
            self.work.follow = false;
            let result = self.sync_inspector();
            self.report(result);
            return;
        }
        let Some(run) = self.work.runs.iter().find(|r| r.id == id) else {
            return;
        };
        let mut action = None;
        let latest = self.work.steps.iter().rev().find(|s| !s.superseded);
        let current = latest.is_some_and(|s| Some(s.id) == inspect.step);
        let stop = run.status == RunStatus::Running;
        let resume = idle
            && current
            && (run.status == RunStatus::Stopped
                || (run.status == RunStatus::Waiting && run.wait != Some(Wait::Confirm)));
        let rerun = !stop
            && idle
            && active
                .is_some_and(|s| s.status != StepStatus::Waiting && Some(s.id) == inspect.step);
        // A row with nothing to do would only leave a gap.
        if stop || resume || rerun {
            ui.horizontal_wrapped(|ui| {
                if stop
                    && ui
                        .add_enabled_ui(self.stop_job.is_none(), |ui| {
                            button(ui, "停止运行", ButtonKind::Secondary)
                        })
                        .inner
                        .clicked()
                {
                    action = Some(Action::Stop(id));
                }
                if resume {
                    let more = run.wait == Some(Wait::Exhausted);
                    let caption = if more {
                        "再试一次"
                    } else {
                        "继续运行"
                    };
                    if button(ui, caption, ButtonKind::Primary).clicked() {
                        action = Some(Action::Resume(id, more));
                    }
                }
                if rerun && button(ui, "从此节点重跑", ButtonKind::Secondary).clicked() {
                    inspect.confirm_rerun = true;
                }
            });
        }
        if inspect.confirm_rerun && idle {
            ui.label("将还原运行副本并重做后续步骤。已发生的外部操作无法撤销。");
            ui.horizontal(|ui| {
                if button(ui, "确认重跑", ButtonKind::Primary).clicked() {
                    action = Some(Action::Rerun(id, node.id.clone()));
                    inspect.confirm_rerun = false;
                }
                if button(ui, "取消", ButtonKind::Ghost).clicked() {
                    inspect.confirm_rerun = false;
                }
            });
        }
        if let Some(action) = action {
            let result = self.launch(action);
            self.report(result);
        }
    }

    /// The run and step waiting for an answer, when that step is on show.
    fn waiting_step(&self) -> Option<(i64, i64)> {
        let run = self.work.active()?;
        let step = self.work.latest()?;
        (run.wait == Some(Wait::Confirm)
            && step.status == StepStatus::Waiting
            && Some(step.id) == self.work.inspect.step)
            .then_some((run.id, step.id))
    }

    /// Passing or sending back, fixed at the foot with the one box either takes.
    fn approval_bar(&mut self, ui: &mut Ui) {
        let Some((run, step)) = self.waiting_step() else {
            return;
        };
        let idle = self.run_idle(run);
        let text = self.work.notes.entry(step).or_default();
        let mut pass = None;
        egui::TopBottomPanel::bottom("approval")
            .frame(
                egui::Frame::new()
                    .fill(theme(ui.ctx()).shell)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show_inside(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(text)
                        .id_salt(("approval", step))
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text("通过：可补充后续步骤要遵守的要求；打回：写明要改什么"),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled_ui(idle, |ui| button(ui, "通过", ButtonKind::Primary))
                        .inner
                        .clicked()
                    {
                        pass = Some(true);
                    }
                    let can_reject = idle && !text.trim().is_empty();
                    if ui
                        .add_enabled_ui(can_reject, |ui| button(ui, "打回", ButtonKind::Secondary))
                        .inner
                        .on_disabled_hover_text("打回时要写明改什么")
                        .clicked()
                    {
                        pass = Some(false);
                    }
                });
            });
        if let Some(pass) = pass {
            let action = decision(run, step, pass, text);
            let result = self.launch(action);
            self.report(result);
        }
    }

    /// The chosen node as the workflow defines it.
    fn definition(&mut self, ui: &mut Ui) {
        let Some(view) = &self.work.view else { return };
        let Ok(node) = view.workflow.node(&self.work.inspect.node) else {
            return;
        };
        let node = node.clone();
        if node.kind == Kind::Agent {
            self.model_row(ui, &node);
            ui.add_space(8.);
        }
        let Some(view) = &self.work.view else { return };
        contents(ui, &view.workflow, &node, view.bodies.get(&node.id));
    }

    /// The model and effort of an AI node: a choice made here is the node's own.
    fn model_row(&mut self, ui: &mut Ui, node: &Node) {
        let editable = self.editable();
        let Some(view) = &self.work.view else { return };
        let Ok(agent) = view.workflow.agent(node) else {
            return;
        };
        if !editable {
            ui.weak(format!(
                "{} · 强度 {}",
                agent.model,
                effort::label(&agent.effort)
            ));
            return;
        }
        let (mut model, mut level) = (agent.model.clone(), agent.effort.clone());
        let before = (model.clone(), level.clone());
        // The client the choice would be saved with.
        let executor = agent.executor_for(&model).to_owned();
        self.model_lists
            .inline_editor(ui, &executor, &mut model, &mut level);
        if (&model, &level) != (&before.0, &before.1) {
            let edit = NodeEdit {
                model: (model != before.0).then_some(model),
                effort: (level != before.1).then_some(level),
                ..Default::default()
            };
            let id = node.id.clone();
            self.change(&format!("已改 {} 的模型", node.title), |w| {
                w.edit_node_full(&id, edit)
            });
        }
    }

    /// The chosen node in the run on show: what it handed over and was given,
    /// then how it went.
    fn process(&mut self, ui: &mut Ui) {
        let Some(view) = &self.work.view else { return };
        let Ok(node) = view.workflow.node(&self.work.inspect.node) else {
            return;
        };
        let t = theme(ui.ctx());
        let info = &self.work.inspect;
        let body = view.bodies.get(&node.id);
        // What a person is asked comes before what they were given.
        if node.kind == Kind::Human {
            question(ui, node, body);
            ui.add_space(6.);
        }
        match self.work.steps.iter().find(|s| Some(s.id) == info.step) {
            None => {
                ui.weak("这个节点还没有执行。");
            }
            Some(step) => {
                if let Some(item) = &step.item {
                    ui.weak(item.label());
                }
                if !step.reason.is_empty() {
                    ui.colored_label(t.fail, &step.reason);
                }
                // Passing without a word leaves empty files behind.
                let outputs: Vec<_> = info
                    .outputs
                    .iter()
                    .filter(|o| std::fs::metadata(&o.path).map_or(true, |m| m.len() > 0))
                    .collect();
                // Pictures of both lists, to be compared together.
                let mut shots = Vec::new();
                let mut clicked = None;
                if !outputs.is_empty() {
                    ui.label(title(t, "产出", 12.));
                    for output in outputs {
                        let label = material(&view.workflow, &node.id, &output.name);
                        let label = scored(&view.workflow, &node.id, &output.name, &output.path, label);
                        if self.gallery.is_picture(&output.path) {
                            shots.push(gallery::Shot {
                                caption: label,
                                path: output.path.clone(),
                                fingerprint: Some(output.fingerprint.clone()),
                            });
                            continue;
                        }
                        let hover = format!(
                            "{}\n指纹：{}\n路径：{}",
                            output.name,
                            output.fingerprint,
                            output.path.display()
                        );
                        let open = if verbatim(&view.workflow, &node.id, &output.name) {
                            &mut self.detail
                        } else {
                            &mut self.document
                        };
                        file_button(ui, &label, &output.path, &hover, open);
                    }
                    clicked = self.gallery.thumbnails(ui, &shots);
                }
                let made = shots.len();
                if !info.inputs.is_empty() {
                    ui.add_space(6.);
                    ui.label(title(t, "收到的材料", 12.));
                    for input in &info.inputs {
                        let what = match input.name.split_once('.') {
                            Some((from, output)) => material(&view.workflow, from, output),
                            None => input.name.clone(),
                        };
                        let what = match input.name.split_once('.') {
                            Some((from, output)) => {
                                scored(&view.workflow, from, output, &input.path, what)
                            }
                            None => what,
                        };
                        let from = weft::flow::source_label(input, &self.work.steps);
                        let suffix = if input.feedback { " · 打回" } else { "" };
                        if self.gallery.is_picture(&input.path) {
                            shots.push(gallery::Shot {
                                caption: format!("{what}{suffix} · {from}"),
                                path: input.path.clone(),
                                fingerprint: Some(input.fingerprint.clone()),
                            });
                            continue;
                        }
                        let hover = format!(
                            "{}\n来源：{from}{suffix}\n指纹：{}\n路径：{}",
                            input.name,
                            input.fingerprint,
                            input.path.display()
                        );
                        let label = format!("{what}{suffix}");
                        let (from, name) = input.name.split_once('.').unwrap_or_default();
                        let open = if input.name == ITEM || verbatim(&view.workflow, from, name) {
                            &mut self.detail
                        } else {
                            &mut self.document
                        };
                        file_button(ui, &label, &input.path, &hover, open);
                    }
                    let received = self.gallery.thumbnails(ui, &shots[made..]);
                    clicked = clicked.or(received.map(|index| made + index));
                }
                if let Some(index) = clicked {
                    self.gallery.open(shots, index);
                }
                if node.kind != Kind::Human {
                    info.progress.render(ui, &mut self.gallery, &mut self.detail);
                }
                ui.add_space(6.);
                ui.label(title(t, "执行过程", 12.));
                info.render(ui);
            }
        }
        if node.kind == Kind::Human {
            return;
        }
        ui.add_space(6.);
        egui::CollapsingHeader::new(title(t, "正文", 12.))
            .id_salt("node_body")
            .show_unindented(ui, |ui| {
                contents(ui, &view.workflow, node, body);
            });
    }

    /// What a line between two nodes carries, and taking it away.
    pub(super) fn edge_editor(&mut self, ui: &mut Ui, edge: canvas::SelectedEdge) {
        let t = theme(ui.ctx());
        let editable = self.editable();
        let Some(view) = &self.work.view else {
            self.canvas.selected_edge = None;
            return;
        };
        let workflow = &view.workflow;
        let (from, to) = (named(workflow, &edge.from), named(workflow, &edge.to));
        let carried: Vec<String> = if edge.back {
            workflow
                .node(&edge.from)
                .ok()
                .and_then(|n| n.on_fail.as_ref())
                .into_iter()
                .flat_map(|back| &back.send)
                .filter_map(|name| name.split_once('.'))
                .map(|(node, output)| material(workflow, node, output))
                .collect()
        } else {
            view.edges
                .iter()
                .find(|e| e.from == edge.from && e.to == edge.to && !e.back)
                .into_iter()
                .flat_map(|e| &e.items)
                .map(|output| material(workflow, &edge.from, output))
                .collect()
        };
        let (heading, what) = if edge.back {
            (format!("{from}没通过时，打回给{to}"), "带回没通过的原因")
        } else {
            (format!("{from}交给{to}"), "传过去")
        };
        let mut close = false;
        let mut delete = false;
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(title(t, heading, 14.)).wrap());
                ui.add_space(6.);
                match (edge.back, carried.is_empty()) {
                    (true, false) => ui.weak(format!("{what}，以及：")),
                    _ => ui.weak(what),
                };
                for item in &carried {
                    ui.label(format!("• {item}"));
                }
                ui.add_space(10.);
                ui.horizontal(|ui| {
                    if editable {
                        delete = button(ui, "删除连线", ButtonKind::Secondary).clicked();
                    }
                    close = button(ui, "关闭", ButtonKind::Ghost).clicked();
                });
            });
        if close {
            self.canvas.selected_edge = None;
        } else if delete {
            self.delete_edge(&edge);
        }
    }
}

/// A verdict on a waiting step: passing, the text is what the later steps must
/// keep to; sending back, it is what to change.
fn decision(run: i64, step: i64, pass: bool, text: &str) -> Action {
    let text = text.trim().to_owned();
    let (note, constraints) = match pass {
        true => (String::new(), text),
        false => (text, String::new()),
    };
    Action::Decide {
        run,
        step,
        pass,
        note,
        constraints,
    }
}

/// Whether an output is read as it is rather than as Markdown. A list keeps one
/// item a line, which Markdown would run together.
fn verbatim(workflow: &Workflow, node: &str, output: &str) -> bool {
    output == LOG
        || output == CHANGES
        || workflow
            .node(node)
            .is_ok_and(|n| matches!(n.gives.get(output), Some(Give::Items { .. })))
}

/// A node's title as a name in a sentence.
pub(super) fn named(workflow: &Workflow, id: &str) -> String {
    format!("「{}」", workflow.node(id).map_or(id, |n| &n.title))
}

/// What the output `output` of `node` is, in words.
fn material(workflow: &Workflow, node: &str, output: &str) -> String {
    if format!("{node}.{output}") == REQUIREMENT {
        return "本次需求".into();
    }
    if format!("{node}.{output}") == ITEM {
        return "当前项".into();
    }
    let about = workflow
        .node(node)
        .ok()
        .and_then(|n| n.gives.get(output))
        .map(Give::about)
        .filter(|about| !about.is_empty());
    match (about, output) {
        (Some(about), _) => about.to_owned(),
        (None, CHANGES) => "代码改动".into(),
        (None, LOG) => "命令日志".into(),
        (None, CONSTRAINTS) => "确认时补充的要求".into(),
        (None, COMMENT) => "打回意见".into(),
        (None, name) => name.to_owned(),
    }
}

/// A score is told by its value as well as by what it is.
fn scored(workflow: &Workflow, node: &str, output: &str, path: &Path, what: String) -> String {
    let number = workflow
        .node(node)
        .is_ok_and(|n| matches!(n.gives.get(output), Some(Give::Number { .. })));
    match std::fs::read_to_string(path) {
        Ok(value) if number => format!("{what}：{}", value.trim()),
        _ => what,
    }
}

/// What a node is there to do, read only: the commands it runs, or its body and,
/// for a person, what there is to look at.
fn contents(ui: &mut Ui, workflow: &Workflow, node: &Node, body: Option<&String>) {
    let t = theme(ui.ctx());
    if node.kind == Kind::Command {
        ui.label(title(t, "会运行的命令", 12.));
        for name in &node.run {
            let argv = workflow.commands.get(name).map_or_else(String::new, |a| a.join(" "));
            code_block(ui, name, &argv);
        }
        return;
    }
    if node.kind == Kind::Agent {
        prose(ui, node, body);
        return;
    }
    question(ui, node, body);
    if !node.reads.is_empty() {
        ui.add_space(6.);
        ui.label(title(t, "要看的材料", 12.));
        for name in &node.reads {
            let (from, output) = name.split_once('.').unwrap_or(("", name));
            let what = material(workflow, from, output);
            match workflow.node(from) {
                Ok(_) => ui.label(format!("• {what}（来自{}）", named(workflow, from))),
                Err(_) => ui.label(format!("• {what}")),
            };
        }
    }
}

/// What a person is asked to confirm.
fn question(ui: &mut Ui, node: &Node, body: Option<&String>) {
    ui.label(title(theme(ui.ctx()), "要你确认", 12.));
    prose(ui, node, body);
}

fn prose(ui: &mut Ui, node: &Node, body: Option<&String>) {
    prose_block(ui, ("body", &node.id), body.map_or("", |b| b.trim_end()));
}

/// One timeline row: an 18 px marker column and its body. Returns the
/// marker's center so rows can be joined by the timeline rule.
pub(super) fn entry(ui: &mut Ui, t: &Theme, body: impl FnOnce(&mut Ui)) -> Pos2 {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 9.;
        let (rect, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
        ui.painter()
            .circle_stroke(rect.center(), 3.5, Stroke::new(1.3f32, t.fg2));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            body(ui);
        });
        rect.center()
    })
    .inner
}

pub(super) fn file_button(
    ui: &mut Ui,
    label: &str,
    path: &Path,
    hover: &str,
    detail: &mut Option<(String, String)>,
) {
    if tag(ui, None, &short(label, 34))
        .on_hover_text(hover)
        .clicked()
    {
        let text = std::fs::read(path)
            .with_context(|| format!("无法读取 {}", path.display()))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_else(|e| format!("{e:#}"));
        *detail = Some((label.to_owned(), text));
    }
}

#[cfg(test)]
mod tests {
    use super::super::canvas::tests::at;
    use super::super::probe::Probe;
    use super::*;
    use std::fs;
    use weft::{flow::Flow, sys};

    /// A repository whose workflow has one node of each kind, stopped at the
    /// person's, and a window following that run.
    fn waiting() -> Result<(tempfile::TempDir, PathBuf, Flow, App, Probe)> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let dir = repo.join("workflows/a");
        fs::create_dir_all(dir.join("nodes"))?;
        fs::write(
            dir.join("workflow.json"),
            r#"{"name":"本地检查","format":1,
            "agent":{"model":"anthropic/claude-opus-5-5","effort":"medium"},
            "commands":{"version":["git","--version"]},"nodes":[
            {"id":"check","kind":"command","title":"检查版本","run":["version"]},
            {"id":"approve","kind":"human","title":"核对版本","reads":["check.log"],
             "on_fail":{"goto":"check","max":2}},
            {"id":"make","kind":"agent","title":"整理结论","reads":["approve.constraints"],
             "gives":{"summary":"结论摘要"}}
        ]}"#,
        )?;
        fs::write(dir.join("nodes/check.md"), "检查版本")?;
        fs::write(dir.join("nodes/approve.md"), "版本号对不对")?;
        fs::write(dir.join("nodes/make.md"), "把结论写成一段话")?;
        sys::git(&repo, &["init"])?;
        sys::git(&repo, &["add", "-A"])?;
        let commit = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "init",
        ];
        sys::git(&repo, &commit)?;
        let home = temp.path().join("home");
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.clone()));
        app.db = Some(Flow::open_in(home.clone())?);
        app.work.starting = Some(0);
        let engine = Flow::open_in(home)?;
        engine.start_text(&dir, &repo, "测试", &|_| {})?;
        let mut ui = Probe::new(&ctx);
        app.layout.max = true;
        ui.size = vec2(1180., 1400.);
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        assert_eq!(app.canvas.selected_id(), Some("approve"), "{:?}", app.last_error);
        Ok((temp, dir, engine, app, ui))
    }

    #[test]
    fn a_run_is_approved_while_another_executes() -> Result<()> {
        let (temp, dir, engine, mut app, mut ui) = waiting()?;
        let other = engine.start_text(&dir, &temp.path().join("repo"), "另一个", &|_| {})?;
        // As one executing elsewhere looks: running, with its lock held.
        let home = temp.path().join("home");
        let lock = fs::File::options()
            .write(true)
            .open(home.join(format!("runs/{other}.lock")))?;
        fs2::FileExt::lock_exclusive(&lock)?;
        rusqlite::Connection::open(home.join("flow.sqlite"))?.execute(
            "UPDATE runs SET status='运行中', wait=NULL WHERE id=?",
            [other],
        )?;
        ui.settle(&mut app);
        assert!(app.work.busy() && app.run_idle(1) && !app.run_idle(other));
        let pass = ui.find(|text, _| text == "通过");
        ui.click(&mut app, pass);
        // It reached the command line, which a test does not have.
        assert!(
            !app.jobs.is_empty()
                || app.last_error.as_ref().is_some_and(|e| e.contains("启动失败")),
            "{:?}",
            app.last_error
        );
        Ok(())
    }

    #[test]
    fn a_run_finished_early_shows_its_conclusion_in_the_list_and_overview() -> Result<()> {
        let (temp, dir, engine, mut app, mut ui) = waiting()?;
        fs::write(
            dir.join("workflow.json"),
            r#"{"name":"提前结束","format":1,"commands":{"version":["git","--version"]},"nodes":[
            {"id":"check","kind":"command","title":"检查版本","run":["version"]}]}"#,
        )?;
        let id = engine.start_text(&dir, &temp.path().join("repo"), "取舍", &|_| {})?;
        // Only an agent step can end a run and none can run here, so the
        // record it would leave is written directly.
        rusqlite::Connection::open(temp.path().join("home/flow.sqlite"))?.execute(
            "INSERT INTO step_events(step,seq,kind,payload)
             SELECT id, 100, 'run_end', ?2 FROM steps WHERE run=?1",
            rusqlite::params![id, r#"{"conclusion":"不做","reason":"没有用户需要它"}"#],
        )?;
        // Followed as a run this window started.
        app.work.starting = Some(id - 1);
        ui.settle(&mut app);
        assert_eq!(app.work.run_id, Some(id), "{:?}", app.last_error);
        app.work.follow = false;
        app.canvas.selected = None;
        ui.settle(&mut app);
        assert!(ui.shows("结论 · 不做"), "{:?}", ui.labels());
        assert!(ui.shows("没有用户需要它"), "{:?}", ui.labels());
        let title = app.work.title();
        let at = ui.find(|text, _| text == title);
        ui.click(&mut app, at);
        ui.settle(&mut app);
        assert!(ui.shows("不做  0:0"), "{:?}", ui.labels());
        Ok(())
    }

    fn handed_over(engine: &Flow, step: i64, name: &str) -> Result<String> {
        let outputs = engine.outputs(step)?;
        let output = outputs.iter().find(|o| o.name == name).context("没有产出")?;
        Ok(fs::read_to_string(&output.path)?)
    }

    /// Types into the one box and returns what either button would send.
    fn verdict(app: &mut App, ui: &mut Probe, pass: bool, text: &str) -> (String, String) {
        let hint = ui.find(|shown, _| shown.starts_with("通过：可补充"));
        ui.click(app, hint);
        ui.type_text(app, text);
        let step = app.work.inspect.step.unwrap();
        match decision(1, step, pass, &app.work.notes[&step]) {
            Action::Decide {
                note, constraints, ..
            } => (note, constraints),
            _ => unreachable!(),
        }
    }

    #[test]
    fn what_is_typed_on_passing_is_kept_to_by_the_later_steps() -> Result<()> {
        let (_temp, _dir, engine, mut app, mut ui) = waiting()?;
        assert!(ui.shows("通过") && ui.shows("打回"), "{:?}", ui.labels());
        let (note, constraints) = verdict(&mut app, &mut ui, true, " 只改文档 ");
        assert_eq!((note.as_str(), constraints.as_str()), ("", "只改文档"));
        let step = app.work.inspect.step.unwrap();
        // The agent step after it cannot run here; the verdict is recorded first.
        let _ = engine.decide_step(1, Some(step), true, &note, &constraints, &|_| {});
        assert_eq!(handed_over(&engine, step, CONSTRAINTS)?, "只改文档");
        assert_eq!(handed_over(&engine, step, COMMENT)?, "");
        Ok(())
    }

    #[test]
    fn what_is_typed_on_sending_back_is_the_comment() -> Result<()> {
        let (_temp, _dir, engine, mut app, mut ui) = waiting()?;
        let (note, constraints) = verdict(&mut app, &mut ui, false, "版本太旧");
        assert_eq!((note.as_str(), constraints.as_str()), ("版本太旧", ""));
        let step = app.work.inspect.step.unwrap();
        engine.decide_step(1, Some(step), false, &note, &constraints, &|_| {})?;
        assert_eq!(handed_over(&engine, step, COMMENT)?, "版本太旧");
        let outputs = engine.outputs(step)?;
        assert!(!outputs.iter().any(|o| o.name == CONSTRAINTS));
        Ok(())
    }

    #[test]
    fn a_call_is_one_line_that_opens_to_the_whole_of_it() -> Result<()> {
        let (temp, _dir, _engine, mut app, mut ui) = waiting()?;
        // Only an agent step calls tools and none can run here, so the record
        // it would leave is written directly.
        let db = rusqlite::Connection::open(temp.path().join("home/flow.sqlite"))?;
        let long = "很长".repeat(3000);
        for (seq, kind, payload) in [
            (
                100,
                "tool_start",
                serde_json::json!({"toolCallId":"1","toolName":"Read",
                    "args":{"file_path":"notes.md"}}),
            ),
            (
                101,
                "tool_end",
                serde_json::json!({"toolCallId":"1","toolName":"tool",
                    "result":{"content":format!("第一行内容\n{long}末尾")}}),
            ),
        ] {
            db.execute(
                "INSERT INTO step_events(step,seq,kind,payload)
                 SELECT id, ?1, ?2, ?3 FROM steps WHERE node='check'",
                rusqlite::params![seq, kind, payload.to_string()],
            )?;
        }
        app.choose_node("check", false)?;
        ui.settle(&mut app);
        assert!(ui.shows("读取 notes.md"), "{:?}", ui.labels());
        assert!(!ui.shows("第一行内容"), "{:?}", ui.labels());
        let line = ui.find(|text, _| text.contains("读取 notes.md"));
        ui.click(&mut app, line);
        assert!(ui.shows("file_path: notes.md"), "{:?}", ui.labels());
        assert!(ui.shows("第一行内容") && ui.shows("末尾"), "{:?}", ui.labels());
        Ok(())
    }

    #[test]
    fn a_running_step_shows_its_list_and_what_it_has_written() -> Result<()> {
        let (temp, _dir, _engine, mut app, mut ui) = waiting()?;
        let db = rusqlite::Connection::open(temp.path().join("home/flow.sqlite"))?;
        // Only an agent step keeps a list, and none can run here: the command
        // step is put back into running and given the record one would leave.
        db.execute(
            "UPDATE steps SET status=?1, finished=NULL, after='' WHERE node='check'",
            [weft::flow::StepStatus::Running.as_str()],
        )?;
        db.execute(
            "DELETE FROM step_events WHERE kind='step_end'
             AND step IN (SELECT id FROM steps WHERE node='check')",
            [],
        )?;
        let tell = |seq: i64, states: [&str; 3]| {
            let items: Vec<_> = ["读现状", "写方案", "列风险"]
                .into_iter()
                .zip(states)
                .map(|(text, status)| serde_json::json!({"text":text,"status":status}))
                .collect();
            db.execute(
                "INSERT INTO step_events(step,seq,kind,payload)
                 SELECT id, ?1, 'tasks', ?2 FROM steps WHERE node='check'",
                rusqlite::params![seq, serde_json::json!({"items":items}).to_string()],
            )
        };
        tell(100, ["doing", "todo", "todo"])?;
        let product = temp.path().join("home/runs/1/product");
        fs::write(product.join(".gitignore"), ".scene/\nnode_modules/\n")?;
        for dir in [".scene/before", "node_modules"] {
            fs::create_dir_all(product.join(dir))?;
        }
        image::RgbaImage::new(4, 4).save(product.join(".scene/before/room.png"))?;
        fs::write(product.join("node_modules/dependency.js"), "")?;
        app.choose_node("check", false)?;

        // The files are listed on another thread.
        let await_shown = |app: &mut App, ui: &mut Probe, wanted: &str| -> Result<()> {
            let since = std::time::Instant::now();
            while !ui.shows(wanted) {
                anyhow::ensure!(
                    since.elapsed().as_secs() < 30,
                    "{wanted} {:?}",
                    ui.labels()
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
                app.sync_inspector()?;
                ui.settle(app);
            }
            Ok(())
        };
        await_shown(&mut app, &mut ui, "文件 · 2 个")?;
        for shown in ["进展", "第 1 次", "限时 60 分钟", ".scene/before/", "room.png", ".gitignore"] {
            assert!(ui.shows(shown), "{shown} {:?}", ui.labels());
        }
        assert!(!ui.shows("dependency.js"), "{:?}", ui.labels());
        let mark = |ui: &Probe, icon: &str, task: &str| ui.shows(&format!("{icon}  {task}"));
        assert!(mark(&ui, icon::CIRCLE_NOTCH, "读现状"), "{:?}", ui.labels());
        assert!(mark(&ui, icon::CIRCLE_DASHED, "写方案"), "{:?}", ui.labels());

        tell(101, ["done", "doing", "todo"])?;
        app.sync_inspector()?;
        ui.settle(&mut app);
        assert!(mark(&ui, icon::CHECK_CIRCLE, "读现状"), "{:?}", ui.labels());
        assert!(mark(&ui, icon::CIRCLE_NOTCH, "写方案"), "{:?}", ui.labels());
        assert!(mark(&ui, icon::CIRCLE_DASHED, "列风险"), "{:?}", ui.labels());
        Ok(())
    }

    #[test]
    fn a_node_reads_as_what_it_does_and_how_it_went() -> Result<()> {
        let (_temp, dir, _engine, mut app, mut ui) = waiting()?;
        for shown in ["核对版本", "要你确认", "版本号对不对", "收到的材料", "命令日志"] {
            assert!(ui.shows(shown), "{shown} {:?}", ui.labels());
        }
        app.choose_node("check", false)?;
        ui.settle(&mut app);
        for shown in ["产出", "命令日志", "执行过程"] {
            assert!(ui.shows(shown), "{shown} {:?}", ui.labels());
        }
        app.load_workflow(dir, None)?;
        app.layout.max = false;
        ui.size = vec2(1600., 1000.);
        ui.settle(&mut app);
        for (id, shown) in [
            ("check", "git --version"),
            ("approve", "版本号对不对"),
            ("make", "把结论写成一段话"),
        ] {
            app.canvas.selected = None;
            ui.settle(&mut app);
            app.canvas.fit();
            ui.settle(&mut app);
            let card = at(&app, id);
            ui.click(&mut app, card);
            assert!(ui.shows(shown), "{shown} {:?}", ui.labels());
            for gone in ["Loop 过程", "定义与产出", "删除此节点", "预览发送上下文"] {
                assert!(!ui.shows(gone), "{gone}");
            }
        }
        // A line says who hands what to whom.
        app.select_edge("check", "approve", false);
        ui.settle(&mut app);
        for shown in ["「检查版本」交给「核对版本」", "• 命令日志", "删除连线"] {
            assert!(ui.shows(shown), "{shown} {:?}", ui.labels());
        }
        Ok(())
    }
}
