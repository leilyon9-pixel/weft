use super::*;
use egui::{Sense, Ui};

use super::background::Action;
use super::panel::Detail;
use anyhow::Context;
use weft::{
    effort,
    flow::{Kind, NodeEdit, OnFail, RunStatus, StepStatus, Wait},
};

impl App {
    /// The chosen node's process and definition, or the run's progress.
    pub(super) fn node_detail(&mut self, ui: &mut Ui) {
        let chosen = self.canvas.selected.is_some();
        if chosen {
            self.detail_tabs(ui);
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(9, 5))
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
                self.canvas.selected_id(),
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
        ui.horizontal_wrapped(|ui| {
            ui.label(title(theme(ui.ctx()), &node.title, 14.));
            ui.weak(format!("{} · {}", kind_name(node.kind), node.id));
            let caption = format!("{}  就此节点对话", icon::CHAT_CIRCLE);
            let saved = self.work.run_id.is_some()
                || self
                    .work
                    .dir
                    .as_ref()
                    .and_then(|dir| self.work.sessions.get(dir))
                    .is_none_or(|s| s.on_disk(&node.id));
            // The last of the row: nothing after it is disabled with it.
            if !saved {
                ui.disable();
            }
            chat = button(ui, &caption, ButtonKind::Secondary)
                .on_disabled_hover_text("保存后可用")
                .clicked();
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

    /// A text of a node, saved when its field loses the keyboard: Enter leaves
    /// a title, Ctrl+Enter a body.
    fn text_field(
        &mut self,
        ui: &mut Ui,
        dir: &Path,
        node: &str,
        field: edit::Field,
        current: &str,
    ) -> egui::Response {
        let widget = egui::Id::new((dir, node, field as u8));
        let mut text = match &self.work.typing {
            Some(typing) if typing.widget == widget => typing.text.clone(),
            _ => current.to_owned(),
        };
        let input = match field {
            edit::Field::Title => egui::TextEdit::singleline(&mut text),
            edit::Field::Body => {
                if ui.memory(|m| m.has_focus(widget))
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
                {
                    ui.memory_mut(|m| m.surrender_focus(widget));
                }
                egui::TextEdit::multiline(&mut text).desired_rows(7)
            }
        };
        let response = ui.add(input.id(widget).desired_width(f32::INFINITY));
        if response.changed() {
            self.work.typing = Some(edit::Typing {
                dir: dir.to_owned(),
                node: node.to_owned(),
                field,
                text,
                widget,
            });
        }
        response
    }

    fn definition(&mut self, ui: &mut Ui) {
        let frozen = self.work.run_id.is_some();
        // Contexts and trials are read from disk.
        let held = !frozen
            && self
                .session()
                .is_some_and(|s| s.pending() && s.unsaved(&self.work.inspect.node));
        let Some(view) = &self.work.view else { return };
        let Ok(node) = view.workflow.node(&self.work.inspect.node) else {
            return;
        };
        let node = node.clone();
        let id = node.id.clone();
        let t = theme(ui.ctx());
        let path = self.work.dir.clone().unwrap_or_default();
        let agent = (node.kind == Kind::Agent)
            .then(|| view.workflow.agent(&node).ok())
            .flatten()
            .cloned();
        let body = view.bodies.get(&id).cloned().unwrap_or_default();
        let available_inputs: Vec<String> = view
            .workflow
            .available_outputs(Some(&id))
            .into_iter()
            .filter(|src| !node.reads.iter().any(|r| r == src))
            .collect();
        let other_nodes: Vec<String> = view
            .workflow
            .nodes
            .iter()
            .filter(|n| n.id != id)
            .map(|n| n.id.clone())
            .collect();
        let can_delete = !frozen && view.workflow.nodes.len() > 1;
        let commands: Vec<String> = view.workflow.commands.keys().cloned().collect();

        let mut edit_source = false;
        let mut preview = false;
        let mut export_local_trial: Option<(i64, i64)> = None;
        let mut export_repo_trial: Option<(i64, i64)> = None;
        let mut open_trial = false;
        let mut open_shared_role: Option<String> = None;
        let mut detach_shared = false;
        let mut start_extract = false;
        let mut add_input_ref: Option<String> = None;
        let mut remove_input_ref: Option<String> = None;
        let mut start_connect = false;
        let mut clear_on_fail = false;
        let mut edit_on_fail_edge = false;
        let mut add_on_fail_target: Option<String> = None;
        let mut delete_node = false;
        let mut node_edit: Option<(String, NodeEdit)> = None;
        if frozen {
            ui.weak("运行快照 · 只读");
            edit_source = button(ui, "编辑源工作流", ButtonKind::Secondary).clicked();
            if let Some(agent) = &agent {
                ui.label(&agent.model);
            }
        } else {
            ui.label(title(t, "节点标题", 12.));
            let response = self.text_field(ui, &path, &id, edit::Field::Title, &node.title);
            if std::mem::take(&mut self.work.focus_title) {
                response.request_focus();
                response.scroll_to_me(None);
                let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
                let end = egui::text::CCursor::new(node.title.chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    end,
                )));
                state.store(ui.ctx(), response.id);
            }
        }
        if let Some(agent) = &agent {
            ui.weak(format!("推理强度 · {}", effort::label(&agent.effort)));
            if !effort::levels(&agent.executor, &agent.model).contains(&agent.effort.as_str()) {
                ui.colored_label(t.fail, "此模型不支持该强度，运行前需改选");
            }
            ui.add_enabled_ui(!held, |ui| {
                ui.horizontal_wrapped(|ui| {
                    preview = button(ui, "预览发送上下文", ButtonKind::Ghost)
                        .on_disabled_hover_text("保存后可用")
                        .clicked();
                    let info = &self.work.inspect;
                    if let Some(run_id) = self.work.run_id
                        && let Some(step) = self
                            .work
                            .steps
                            .iter()
                            .find(|s| Some(s.id) == info.step && !s.before.is_empty())
                    {
                        if button(ui, "导出样例并试跑", ButtonKind::Secondary).clicked() {
                            export_local_trial = Some((run_id, step.attempt));
                        }
                        if button(ui, "导出到工程 cases/", ButtonKind::Ghost)
                            .on_hover_text("将本步骤固定快照导出至 <工程>/cases/ 便于团队共享复验")
                            .clicked()
                        {
                            export_repo_trial = Some((run_id, step.attempt));
                        }
                    } else {
                        open_trial = button(ui, "试跑对比台", ButtonKind::Ghost)
                            .on_disabled_hover_text("保存后可用")
                            .clicked();
                    }
                });
            });
        }
        if let Some(role) = &node.role {
            ui.label(title(t, format!("共享角色 · {role}"), 12.));
            if !node.bind.is_empty() {
                let pairs: Vec<_> = node
                    .bind
                    .iter()
                    .map(|(slot, src)| format!("{slot} ← {src}"))
                    .collect();
                ui.weak(format!("输入绑定：{}", pairs.join(" · ")));
            }
            if !node.knowledge.is_empty() {
                let pairs: Vec<_> = node
                    .knowledge
                    .iter()
                    .map(|(slot, file)| format!("{slot} ← {file}"))
                    .collect();
                ui.weak(format!("知识来源：{}", pairs.join(" · ")));
            }
            if !frozen {
                ui.horizontal_wrapped(|ui| {
                    if let Some((role_id, _)) = role.split_once('@')
                        && button(ui, "打开共享节点编辑", ButtonKind::Secondary).clicked()
                    {
                        open_shared_role = Some(role_id.to_owned());
                    }
                    if button(ui, "转为本地副本自由编辑", ButtonKind::Ghost).clicked() {
                        detach_shared = true;
                    }
                });
            }
        } else if !frozen
            && node.kind == Kind::Agent
            && button(ui, "提取为共享节点", ButtonKind::Ghost).clicked()
        {
            start_extract = true;
        }
        if !frozen && let Some(agent) = &agent {
            ui.label(title(t, "订阅模型", 12.));
            let picking = self.work.picking.as_ref().filter(|p| p.0 == id);
            let mut model = picking.map_or_else(|| agent.model.clone(), |p| p.1.clone());
            let mut level = agent.effort.clone();
            // The client the choice would be saved with.
            let executor = agent.executor_for(&model).to_owned();
            self.model_lists
                .editor(ui, &executor, &mut model, &mut level);
            if model.ends_with('/') {
                self.work.picking = Some((id.clone(), model));
            } else {
                self.work.picking = None;
                if model != agent.model || level != agent.effort {
                    node_edit = Some((
                        format!("已改 {id} 的模型"),
                        NodeEdit {
                            model: (model != agent.model).then_some(model),
                            effort: (level != agent.effort).then_some(level),
                            ..Default::default()
                        },
                    ));
                }
            }
            if node.role.is_none() {
                let mut writes = node.writes;
                if ui
                    .checkbox(&mut writes, "允许修改产品代码（writes）")
                    .changed()
                {
                    node_edit = Some((
                        format!("已改 {id} 的写权限"),
                        NodeEdit {
                            writes: Some(writes),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        if !frozen && node.kind == Kind::Command {
            ui.label(title(t, "运行的命令", 12.));
            let mut run = node.run.clone();
            for name in &commands {
                let mut chosen = run.contains(name);
                if ui.checkbox(&mut chosen, name).changed() {
                    if chosen {
                        run.push(name.clone());
                    } else {
                        run.retain(|r| r != name);
                    }
                }
            }
            if commands.is_empty() {
                ui.weak("工作流还没有定义命令，请在 workflow.json 的 commands 里添加");
            }
            if run != node.run {
                node_edit = Some((
                    format!("已改 {id} 的命令"),
                    NodeEdit {
                        run: Some(run),
                        ..Default::default()
                    },
                ));
            }
        }
        if let Some(role) = &node.role {
            ui.label(title(t, format!("共享角色正文 · {role}（只读）"), 12.));
            prose_block(ui, &id, &body);
            if !frozen {
                ui.weak("点上方「打开共享节点编辑」改公共版本，或「转为本地副本自由编辑」仅改本流程。");
            }
        } else if frozen {
            ui.label(title(t, format!("nodes/{id}.md"), 12.));
            prose_block(ui, &id, &body);
        } else {
            ui.label(title(t, format!("提示词正文 · nodes/{id}.md"), 12.));
            self.text_field(ui, &path, &id, edit::Field::Body, &body);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(title(t, "输入与连线", 12.));
            if !frozen && button(ui, "连线到", ButtonKind::Ghost).clicked() {
                start_connect = true;
            }
        });
        let info = &self.work.inspect;
        if info.inputs.is_empty() {
            for name in &node.reads {
                ui.horizontal(|ui| {
                    ui.label(name);
                    if !frozen && icon_button(ui, icon::X, "断开此输入连线").clicked() {
                        remove_input_ref = Some(name.clone());
                    }
                });
            }
        }
        for input in &info.inputs {
            let from = weft::flow::source_label(input, &self.work.steps);
            let fp = weft::flow::short_fingerprint(&input.fingerprint);
            let suffix = if input.feedback { " · 打回" } else { "" };
            let label = format!("{} ← {from}{suffix}", input.name);
            let hover = format!(
                "来源：{from}{suffix}\n指纹：{}\n路径：{}",
                input.fingerprint,
                input.path.display()
            );
            file_button(ui, &label, &input.path, &hover, &mut self.detail);
            ui.weak(format!("  {fp}"));
        }
        if !frozen && !available_inputs.is_empty() {
            egui::ComboBox::from_id_salt(("add_input", &id))
                .selected_text("+ 添加上游输入连线")
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for src in &available_inputs {
                        if ui.selectable_label(false, src).clicked() {
                            add_input_ref = Some(src.clone());
                        }
                    }
                });
        }
        ui.label(title(t, "产出", 12.));
        for output in &info.outputs {
            let fp = weft::flow::short_fingerprint(&output.fingerprint);
            let label = format!("{} · {fp}", output.name);
            let hover = format!(
                "指纹：{}\n路径：{}",
                output.fingerprint,
                output.path.display()
            );
            file_button(ui, &label, &output.path, &hover, &mut self.detail);
        }
        if info.outputs.is_empty() {
            for name in node.gives.keys() {
                ui.label(name);
            }
            if node.writes {
                ui.weak("changes · 代码 diff");
            }
            if node.kind == Kind::Command {
                ui.weak("log · 命令日志");
            }
            if node.kind == Kind::Human {
                ui.weak("constraints · 生效约束");
                ui.weak("comment · 备注 / 打回意见");
            }
        }
        if let Some(back) = &node.on_fail {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("不通过 → {} · 最多 {} 次", back.goto, back.max));
                if !frozen {
                    if button(ui, "编辑回边", ButtonKind::Ghost).clicked() {
                        edit_on_fail_edge = true;
                    }
                    if button(ui, "清除", ButtonKind::Ghost).clicked() {
                        clear_on_fail = true;
                    }
                }
            });
        } else if !frozen && !other_nodes.is_empty() {
            egui::ComboBox::from_id_salt(("add_back", &id))
                .selected_text("+ 添加失败回边（on_fail）")
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for target in &other_nodes {
                        if ui.selectable_label(false, format!("打回至 → {target}")).clicked() {
                            add_on_fail_target = Some(target.clone());
                        }
                    }
                });
        }
        if can_delete {
            ui.add_space(10.);
            ui.separator();
            if button(ui, "删除此节点", ButtonKind::Ghost).clicked() {
                delete_node = true;
            }
        }
        if edit_source {
            let result = self
                .load_workflow(path, None)
                .and_then(|_| self.choose_node(&id, false));
            self.report(result);
            return;
        }
        if let Some(role_id) = open_shared_role {
            let result = self.open_role_editor(&role_id);
            self.report(result);
            return;
        }
        if start_extract {
            self.editors.extract_role = Some(roles::ExtractRoleDialog {
                node_id: id.clone(),
                role_id: id.replace('_', "-"),
                version: "1.0.0".into(),
            });
            return;
        }
        if start_connect {
            self.perform(edit::Command::ConnectFrom(id));
            return;
        }
        if edit_on_fail_edge && let Some(back) = &node.on_fail {
            self.select_edge(&id, &back.goto, true);
            return;
        }
        if delete_node {
            self.delete_node(&id);
            return;
        }
        if let Some(target) = add_on_fail_target {
            let back = OnFail {
                goto: target.clone(),
                max: 2,
                send: Vec::new(),
            };
            let label = format!("已添加 {id} → {target} 的失败回边");
            if self
                .change(&label, |w| w.set_on_fail(&id, Some(back)))
                .is_some()
            {
                self.select_edge(&id, &target, true);
            }
            return;
        }
        if let Some((label, change)) = node_edit {
            self.change(&label, |w| w.edit_node_full(&id, change));
            return;
        }
        if detach_shared {
            self.change(&format!("已转为本地副本 {id}"), |w| w.detach_role(&id));
            return;
        }
        if clear_on_fail {
            self.change(&format!("已清除 {id} 的失败回边"), |w| {
                w.set_on_fail(&id, None)
            });
            return;
        }
        if let Some(source) = add_input_ref {
            self.change(&format!("已连接 {source} → {id}"), |w| {
                w.connect(&source, &id, None)
            });
            return;
        }
        if let Some(source) = remove_input_ref {
            self.change(&format!("已断开 {source} → {id}"), |w| {
                match source.split_once('.').filter(|(from, _)| *from != "run") {
                    Some((from, item)) => w.disconnect(from, &id, Some(item)),
                    None => {
                        let mut reads = w.node(&id)?.reads.clone();
                        let mut bind = w.node(&id)?.bind.clone();
                        reads.retain(|r| r != &source);
                        bind.retain(|_, v| v != &source);
                        w.edit_node_full(
                            &id,
                            NodeEdit {
                                reads: Some(reads),
                                bind: Some(bind),
                                ..Default::default()
                            },
                        )
                    }
                }
            });
            return;
        }
        if let Some((run_id, attempt)) = export_local_trial {
            let result = self.export_and_open_trial(run_id, &id, attempt, false);
            self.report(result);
            return;
        }
        if let Some((run_id, attempt)) = export_repo_trial {
            let result = self.export_and_open_trial(run_id, &id, attempt, true);
            self.report(result);
            return;
        }
        if open_trial {
            self.open_trial_panel(None);
            return;
        }
        if preview {
            let result = self
                .db
                .as_ref()
                .context("运行库不可用")
                .and_then(|db| db.preview(&path, &id, self.work.run_id, self.project.as_deref()));
            match result {
                Ok(layers) => {
                    let text = format!(
                        "=== 引擎限制（system）===\n{}\n\n=== 角色正文 ===\n{}\n\n=== 本次绑定与材料 ===\n{}",
                        layers.system.trim_end(),
                        layers.role.trim_end(),
                        layers.bindings.trim_start()
                    );
                    self.detail = Some((format!("发送上下文预览 · {id}"), text));
                }
                Err(err) => self.report(Err(err)),
            }
        }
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
                            ui.label(title(t, "最多打回次数", 12.));
                            let mut changed = false;
                            ui.horizontal(|ui| {
                                if ui.button("−").clicked() && back.max > 1 {
                                    back.max -= 1;
                                    changed = true;
                                }
                                ui.label(format!("{} 次", back.max));
                                if ui.button("+").clicked() && back.max < 20 {
                                    back.max += 1;
                                    changed = true;
                                }
                            });
                            ui.add_space(6.);
                            ui.label(title(t, "打回时带回的产出材料", 12.));
                            for out in &from_outputs {
                                let full = format!("{}.{out}", edge.from);
                                let mut checked = back.send.iter().any(|s| s == &full);
                                if ui.checkbox(&mut checked, &full).changed() {
                                    if checked {
                                        back.send.push(full);
                                    } else {
                                        back.send.retain(|s| s != &full);
                                    }
                                    changed = true;
                                }
                            }
                            if changed {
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

fn file_button(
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
