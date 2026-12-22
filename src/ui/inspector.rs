use super::*;
use egui::{Sense, Ui};

use super::background::Action;
use super::panel::Detail;
use anyhow::Context;
use weft::{
    flow::{OnFail, RunStatus, StepStatus, Wait},
};

impl App {
    /// The chosen node's process and definition, or the run's progress.
    pub(super) fn node_detail(&mut self, ui: &mut Ui) {
        let chosen = self.canvas.selected.is_some();
        if chosen {
            self.detail_tabs(ui);
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(9, 0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.controls(ui);
                });
            ui.separator();
            if self.page == Detail::Process {
                self.approval_bar(ui);
            }
        }
        let live = self.page == Detail::Process
            && self
                .work
                .active()
                .is_some_and(|r| r.status == RunStatus::Running);
        egui::ScrollArea::vertical()
            .id_salt((
                self.page,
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
                        ui.spacing_mut().text_edit_width = ui.available_width();
                        ui.spacing_mut().combo_width = ui.available_width();
                        if !chosen {
                            self.overview(ui);
                        } else if self.page == Detail::Process {
                            self.process(ui);
                        } else {
                            self.definition(ui);
                        }
                    });
            });
    }

    fn detail_tabs(&mut self, ui: &mut Ui) {
        let (events, outputs) = (self.work.inspect.count, self.work.inspect.outputs.len());
        ui.horizontal(|ui| {
            ui.add_space(6.);
            ui.spacing_mut().item_spacing.x = 4.;
            for (page, name, count) in [
                (Detail::Process, "Loop 过程", events),
                (Detail::Definition, "定义与产出", outputs),
            ] {
                if tab_button(ui, self.page == page, name, Some(count)) {
                    self.page = page;
                }
            }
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
            ui.label(format!("#{} · {}", run.id, run.status.as_str()));
            prose_block(ui, run.id, &run.requirement);
            ui.weak(&run.branch);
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
        let Some(view) = &self.work.view else { return };
        let inspect = &mut self.work.inspect;
        let Ok(node) = view.workflow.node(&inspect.node) else {
            return;
        };
        let mut chat = false;
        let saved = self.work.run_id.is_some()
            || self
                .work
                .dir
                .as_ref()
                .and_then(|dir| self.work.sessions.get(dir))
                .is_none_or(|s| s.on_disk(&node.id));
        // One row, to leave the height below: the button keeps its width and
        // the names take what is left.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let caption = format!("{}  就此节点对话", icon::CHAT_CIRCLE);
                chat = ui
                    .add_enabled_ui(saved, |ui| button(ui, &caption, ButtonKind::Secondary))
                    .inner
                    .on_disabled_hover_text("保存后可用")
                    .clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let name = title(theme(ui.ctx()), &node.title, 14.);
                    ui.add(egui::Label::new(name).truncate());
                    let kind = format!("{} · {}", kind_name(node.kind), node.id);
                    ui.add(egui::Label::new(egui::RichText::new(kind).weak()).truncate());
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
        } else if let Some(step) = selected {
            ui.weak(format!(
                "第 {} 次 · {}  {}",
                step.attempt,
                step.status.as_str(),
                short(&step.activity, 24)
            ));
        }
        if pinned != inspect.pinned {
            inspect.pinned = pinned;
            self.work.follow = false;
            let result = self.sync_inspector();
            self.report(result);
            return;
        }
        if self.page != Detail::Process {
            return;
        }
        let Some(run) = self.work.runs.iter().find(|r| r.id == id) else {
            return;
        };
        let mut action = None;
        let latest = self.work.steps.iter().rev().find(|s| !s.superseded);
        let current = latest.is_some_and(|s| Some(s.id) == inspect.step);
        let idle = self.job.is_none()
            && !self
                .work
                .runs
                .iter()
                .any(|r| r.status == RunStatus::Running);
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
                        "追加一次回边并继续"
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

    /// Passing or sending back, fixed at the foot so neither needs scrolling to.
    fn approval_bar(&mut self, ui: &mut Ui) {
        let Some((run, step)) = self.waiting_step() else {
            return;
        };
        let idle = self.job.is_none() && !self.work.busy();
        let note = self.work.notes.get(&step).cloned().unwrap_or_default();
        let constraints = self.work.constraints.get(&step).cloned().unwrap_or_default();
        let mut action = None;
        egui::TopBottomPanel::bottom("approval")
            .frame(
                egui::Frame::new()
                    .fill(theme(ui.ctx()).shell)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let can_reject =
                        idle && !note.trim().is_empty() && constraints.trim().is_empty();
                    if ui
                        .add_enabled_ui(idle, |ui| button(ui, "通过并继续", ButtonKind::Primary))
                        .inner
                        .clicked()
                    {
                        action = Some(Action::Decide {
                            run,
                            step,
                            pass: true,
                            note: note.clone(),
                            constraints: constraints.clone(),
                        });
                    }
                    let reject_btn = ui
                        .add_enabled_ui(can_reject, |ui| button(ui, "打回", ButtonKind::Secondary))
                        .inner;
                    let reject_btn = if !constraints.trim().is_empty() {
                        reject_btn
                            .on_disabled_hover_text("打回时请清空「生效约束」，将要求写入意见框")
                    } else {
                        reject_btn.on_disabled_hover_text("打回时需填写修改意见")
                    };
                    if reject_btn.clicked() {
                        action = Some(Action::Decide {
                            run,
                            step,
                            pass: false,
                            note: note.clone(),
                            constraints: String::new(),
                        });
                    }
                });
            });
        if let Some(action) = action {
            let result = self.launch(action);
            self.report(result);
        }
    }

    fn process(&mut self, ui: &mut Ui) {
        if self.work.active().is_none() {
            ui.weak("选择运行记录后查看这个节点的 Loop 过程。");
            return;
        }
        let waiting = self.waiting_step().is_some();
        let info = &mut self.work.inspect;
        let Some(step) = info.step else {
            ui.weak("这个节点还没有执行。");
            return;
        };
        if waiting {
            let note = self.work.notes.entry(step).or_default();
            let constraints = self.work.constraints.entry(step).or_default();
            let t = theme(ui.ctx());
            ui.label(title(t, "审批材料", 13.));
            for input in &info.inputs {
                let from = weft::flow::source_label(input, &self.work.steps);
                let label = format!("{} · {from}", input.name);
                let hover = format!(
                    "来源：{from}\n指纹：{}\n路径：{}",
                    input.fingerprint,
                    input.path.display()
                );
                file_button(ui, &label, &input.path, &hover, &mut self.detail);
            }
            ui.label(title(t, "生效约束（仅通过时生效）", 12.));
            ui.add(
                egui::TextEdit::multiline(constraints)
                    .id_salt(("approval_constraints", step))
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("可选：通过时追加的新要求，实现与验收都会收到并核对"),
            );
            ui.label(title(t, "备注 / 打回意见", 12.));
            ui.add(
                egui::TextEdit::multiline(note)
                    .id_salt(("approval", step))
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("通过时仅为普通备注（不参与验收判定）；打回时必填修改要求"),
            );
            ui.separator();
        }
        for output in &info.outputs {
            let label = match output.name.as_str() {
                "changes" => "查看代码 diff",
                "log" => "查看命令日志",
                _ => continue,
            };
            let hover = format!(
                "指纹：{}\n路径：{}",
                output.fingerprint,
                output.path.display()
            );
            file_button(ui, label, &output.path, &hover, &mut self.detail);
        }
        if let Some(s) = self.work.steps.iter().find(|s| s.id == step) {
            if !s.reason.is_empty() {
                ui.colored_label(theme(ui.ctx()).fail, &s.reason);
            }
            if info.count == 0 {
                ui.weak(format!("{} · {}", s.started, s.status.as_str()));
            }
        }
        info.render(ui, &mut self.detail);
    }

    pub(super) fn edge_editor(&mut self, ui: &mut Ui, edge: canvas::SelectedEdge) {
        let t = theme(ui.ctx());
        let Some(view) = &self.work.view else {
            self.canvas.selected_edge = None;
            return;
        };
        let Some(path) = self.work.dir.clone() else {
            return;
        };
        let frozen = self.work.run_id.is_some();
        let kind_label = if edge.back {
            "失败回边（虚线 · on_fail）"
        } else {
            "数据流连线（实线 · reads）"
        };
        let mut close = false;
        let mut delete_edge = false;
        let mut edit_source = false;
        let mut toggle_item: Option<(String, bool)> = None;
        let mut update_return: Option<OnFail> = None;

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(title(t, format!("连线 · {} → {}", edge.from, edge.to), 14.));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "关闭", ButtonKind::Ghost).clicked() {
                            close = true;
                        }
                    });
                });
                ui.weak(kind_label);
            });
        ui.separator();

        let from_outputs = view.workflow.node_outputs(&edge.from).unwrap_or_default();
        let current_edge_items: Vec<String> = view
            .edges
            .iter()
            .find(|e| e.from == edge.from && e.to == edge.to && e.back == edge.back)
            .map(|e| e.items.clone())
            .unwrap_or_default();
        let current_back = view
            .workflow
            .node(&edge.from)
            .ok()
            .and_then(|n| n.on_fail.clone());

        egui::ScrollArea::vertical()
            .id_salt(("edge_editor", &edge.from, &edge.to, edge.back))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if frozen {
                            ui.weak("运行快照 · 只读");
                            if button(ui, "编辑源工作流", ButtonKind::Secondary).clicked() {
                                edit_source = true;
                            }
                            ui.add_space(6.);
                            ui.label(title(t, "传递材料", 12.));
                            for item in &current_edge_items {
                                ui.label(format!("• {item}"));
                            }
                            return;
                        }
                        if !edge.back {
                            ui.label(title(t, "勾选要传递的上游产出（实时生效）", 12.));
                            for out in &from_outputs {
                                let mut checked = current_edge_items.iter().any(|i| i == out);
                                if ui.checkbox(&mut checked, format!("{}.{out}", edge.from)).changed()
                                {
                                    toggle_item = Some((out.clone(), checked));
                                }
                            }
                            ui.add_space(10.);
                            if button(ui, "删除此连线", ButtonKind::Secondary).clicked() {
                                delete_edge = true;
                            }
                        } else if let Some(mut back) = current_back.clone() {
                            let outputs: Vec<String> = from_outputs
                                .iter()
                                .map(|out| format!("{}.{out}", edge.from))
                                .collect();
                            if form::return_fields(ui, &outputs, &mut back) {
                                update_return = Some(back);
                            }
                            ui.add_space(10.);
                            if button(ui, "删除此失败回边", ButtonKind::Secondary).clicked() {
                                delete_edge = true;
                            }
                        }
                    });
            });

        if close {
            self.canvas.selected_edge = None;
            return;
        }
        if edit_source {
            let r = self.load_workflow(path, None);
            self.report(r);
            return;
        }
        if delete_edge {
            self.delete_edge(&edge);
        } else if let Some((out, add)) = toggle_item {
            let name = format!("{}.{out}", edge.from);
            self.change(&format!("已改 {} → {} 的传递内容", edge.from, edge.to), |w| {
                if add {
                    w.connect(&name, &edge.to, None)
                } else {
                    w.disconnect(&edge.from, &edge.to, Some(&out))
                }
            });
        } else if let Some(back) = update_return {
            self.change(&format!("已改 {} 的失败回边", edge.from), |w| {
                w.set_on_fail(&edge.from, Some(back))
            });
        }
    }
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
