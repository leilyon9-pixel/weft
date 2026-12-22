use super::*;
use egui::{FontId, Sense, Ui, pos2};

use super::background::Action;
use anyhow::Context;
use weft::{
    effort,
    flow::{Kind, NodeEdit, OnFail, RunStatus, StepStatus, Wait, Workflow},
};

/// Unsaved edits stay with the source node while browsing other nodes or runs.
pub(super) struct Draft {
    original_title: String,
    original_body: String,
    original_model: String,
    original_effort: String,
    original_writes: bool,
    title: String,
    body: String,
    model: String,
    effort: String,
    writes: bool,
}

impl Draft {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_trial(
        title: String,
        original_body: String,
        body: String,
        original_model: String,
        model: String,
        original_effort: String,
        effort: String,
        writes: bool,
    ) -> Self {
        Self {
            original_title: title.clone(),
            original_body,
            original_model,
            original_effort,
            original_writes: writes,
            title,
            body,
            model,
            effort,
            writes,
        }
    }
}

impl App {
    pub(super) fn inspector(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        egui::SidePanel::right("inspector")
            .default_width(RIGHT_WIDTH)
            .width_range(248.0..=(ctx.available_rect().width() - 440.).clamp(248., 520.))
            .resizable(true)
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 1,
                right: 5,
                top: 0,
                bottom: 5,
            }))
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.painter().rect_stroke(
                    ui.max_rect(),
                    6,
                    Stroke::new(1.0_f32, t.groove),
                    egui::StrokeKind::Inside,
                );
                if self.editors.role_draft.is_some() {
                    self.role_editor_panel(ui);
                    return;
                }
                if let Some(edge) = self.canvas.selected_edge.clone() {
                    self.edge_editor(ui, edge);
                    return;
                }
                if self.work.dir.is_none() {
                    self.tab = Tab::Chat;
                    self.chat_panel(ui);
                    return;
                }
                let info = &self.work.inspect;
                self.tabs(ui, (Some(info.count), Some(info.outputs.len())));
                if self.tab == Tab::Chat {
                    self.chat_panel(ui);
                    return;
                }
                if self.canvas.selected.is_some() {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(9, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.controls(ui);
                        });
                    ui.separator();
                }
                let live = self.tab == Tab::Process
                    && self
                        .work
                        .active()
                        .is_some_and(|r| r.status == RunStatus::Running);
                egui::ScrollArea::vertical()
                    .id_salt((
                        self.tab,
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
                                if self.canvas.selected.is_none() {
                                    self.overview(ui);
                                } else if self.tab == Tab::Process {
                                    self.process(ui);
                                } else {
                                    self.definition(ui);
                                }
                            });
                    });
            });
    }

    fn overview(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let Some(view) = &self.work.view else {
            ui.label(title(t, "工作流", 14.));
            ui.weak("从工程的 workflows 目录选择工作流，或在左侧打开共享工作流目录。");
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
        ui.horizontal_wrapped(|ui| {
            ui.label(title(theme(ui.ctx()), &node.title, 14.));
            ui.weak(format!("{} · {}", kind_name(node.kind), node.id));
        });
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
        if self.tab != Tab::Process {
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
        ui.horizontal_wrapped(|ui| {
            if run.status == RunStatus::Running {
                if ui
                    .add_enabled_ui(self.stop_job.is_none(), |ui| {
                        button(ui, "停止运行", ButtonKind::Secondary)
                    })
                    .inner
                    .clicked()
                {
                    action = Some(Action::Stop(id));
                }
            } else if idle {
                if current
                    && (run.status == RunStatus::Stopped
                        || (run.status == RunStatus::Waiting && run.wait != Some(Wait::Confirm)))
                {
                    let more = run.wait == Some(Wait::Exhausted);
                    if button(
                        ui,
                        if more {
                            "追加一次回边并继续"
                        } else {
                            "继续运行"
                        },
                        ButtonKind::Primary,
                    )
                    .clicked()
                    {
                        action = Some(Action::Resume(id, more));
                    }
                }
                if active
                    .is_some_and(|s| s.status != StepStatus::Waiting && Some(s.id) == inspect.step)
                    && button(ui, "从此节点重跑", ButtonKind::Secondary).clicked()
                {
                    inspect.confirm_rerun = true;
                }
            }
        });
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

    fn process(&mut self, ui: &mut Ui) {
        let Some(run) = self.work.active() else {
            ui.weak("选择运行记录后查看这个节点的 Loop 过程。");
            return;
        };
        let id = run.id;
        let waiting = run.wait == Some(Wait::Confirm)
            && self.work.latest().is_some_and(|s| {
                Some(s.id) == self.work.inspect.step && s.status == StepStatus::Waiting
            });
        let idle = self.job.is_none() && !self.work.busy();
        let info = &mut self.work.inspect;
        let Some(step) = info.step else {
            ui.weak("这个节点还没有执行。");
            return;
        };
        let mut action = None;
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
            ui.horizontal_wrapped(|ui| {
                let can_reject = idle && !note.trim().is_empty() && constraints.trim().is_empty();
                if ui
                    .add_enabled_ui(idle, |ui| button(ui, "通过并继续", ButtonKind::Primary))
                    .inner
                    .clicked()
                {
                    action = Some(Action::Decide {
                        run: id,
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
                    reject_btn.on_disabled_hover_text("打回时请清空「生效约束」，将要求写入意见框")
                } else {
                    reject_btn.on_disabled_hover_text("打回时需填写修改意见")
                };
                if reject_btn.clicked() {
                    action = Some(Action::Decide {
                        run: id,
                        step,
                        pass: false,
                        note: note.clone(),
                        constraints: String::new(),
                    });
                }
            });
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
        if let Some(action) = action {
            let result = self.launch(action);
            self.report(result);
        }
    }

    fn definition(&mut self, ui: &mut Ui) {
        let Some(view) = &self.work.view else { return };
        let info = &mut self.work.inspect;
        let Ok(node) = view.workflow.node(&info.node) else {
            return;
        };
        let id = node.id.clone();
        let t = theme(ui.ctx());
        let frozen = self.work.run_id.is_some();
        let mut edit = false;
        let path = self.work.dir.clone().unwrap();
        let key = (path.clone(), id.clone());
        let agent = (node.kind == Kind::Agent).then(|| view.workflow.agent(node).unwrap());
        let model = agent.map_or("", |a| a.model.as_str());
        let level = agent.map_or("", |a| a.effort.as_str());
        let executor = agent.map_or("auto", |a| a.executor.as_str());
        let body = &view.bodies[&id];
        let node_title = node.title.clone();
        let node_writes = node.writes;
        let node_kind = node.kind;
        let node_role = node.role.clone();
        let node_reads = node.reads.clone();
        let node_on_fail = node.on_fail.clone();
        let can_delete = !frozen && view.workflow.nodes.len() > 1;
        let available_inputs: Vec<String> = view
            .workflow
            .available_outputs(Some(&id))
            .into_iter()
            .filter(|src| !node_reads.iter().any(|r| r == src))
            .collect();
        let other_nodes: Vec<String> = view
            .workflow
            .nodes
            .iter()
            .filter(|n| n.id != id)
            .map(|n| n.id.clone())
            .collect();
        let mut save = false;
        let mut discard = false;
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
        if frozen {
            ui.weak("运行快照 · 只读");
            edit = button(ui, "编辑源工作流", ButtonKind::Secondary).clicked();
            if agent.is_some() {
                ui.label(model);
            }
        }
        if let Some(agent) = agent {
            ui.weak(format!("推理强度 · {}", effort::label(&agent.effort)));
            if !effort::levels(&agent.executor, &agent.model).contains(&agent.effort.as_str()) {
                ui.colored_label(t.fail, "此模型不支持该强度，运行前需改选");
            }
            ui.horizontal_wrapped(|ui| {
                if button(ui, "预览发送上下文", ButtonKind::Ghost).clicked() {
                    preview = true;
                }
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
                } else if button(ui, "试跑对比台", ButtonKind::Ghost).clicked() {
                    open_trial = true;
                }
            });
        }
        if let Some(role) = &node_role {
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
        } else if !frozen && node_kind == Kind::Agent {
            if button(ui, "提取为共享节点", ButtonKind::Ghost).clicked() {
                start_extract = true;
            }
        }
        if frozen {
            let heading = match &node_role {
                Some(role) => format!("角色正文（{role}）"),
                None => format!("nodes/{id}.md"),
            };
            ui.label(title(t, heading, 12.));
            prose_block(ui, &id, body);
        } else {
            let draft = self.work.edits.entry(key.clone()).or_insert_with(|| Draft {
                original_title: node_title.clone(),
                title: node_title.clone(),
                original_body: body.clone(),
                body: body.clone(),
                original_model: model.into(),
                model: model.into(),
                original_effort: level.into(),
                effort: level.into(),
                original_writes: node_writes,
                writes: node_writes,
            });
            ui.label(title(t, "节点标题", 12.));
            ui.text_edit_singleline(&mut draft.title);
            if agent.is_some() {
                ui.label(title(t, "订阅模型", 12.));
                self.model_lists
                    .editor(ui, executor, &mut draft.model, &mut draft.effort);
                if node_role.is_none() {
                    ui.checkbox(&mut draft.writes, "允许修改产品代码（writes）");
                }
            }
            if let Some(role) = &node_role {
                ui.label(title(t, format!("共享角色正文 · {role}（只读）"), 12.));
                prose_block(ui, &id, body);
                ui.weak("点上方「打开共享节点编辑」改公共版本，或「转为本地副本自由编辑」仅改本流程。");
            } else {
                ui.label(title(t, format!("提示词正文 · nodes/{id}.md"), 12.));
                ui.add(
                    egui::TextEdit::multiline(&mut draft.body)
                        .id_salt(("body", &key))
                        .desired_width(f32::INFINITY)
                        .desired_rows(7),
                );
            }
            let conflict = draft.original_title != node_title
                || draft.original_body != *body
                || draft.original_model != model
                || draft.original_effort != level
                || draft.original_writes != node_writes;
            let changed = draft.title != node_title
                || draft.body != *body
                || draft.model != model
                || draft.effort != level
                || draft.writes != node_writes;
            ui.horizontal_wrapped(|ui| {
                save = ui
                    .add_enabled_ui(changed && !conflict && !draft.model.ends_with('/'), |ui| {
                        button(ui, "保存到工作流", ButtonKind::Primary)
                    })
                    .inner
                    .clicked();
                if changed || conflict {
                    discard = button(ui, "放弃草稿", ButtonKind::Ghost).clicked();
                }
            });
            if conflict {
                ui.colored_label(
                    t.fail,
                    "源文件已更新。请保留需要的草稿内容，再放弃草稿并重新编辑。",
                );
            } else if changed {
                ui.weak("草稿未保存 · 保存后对新运行生效");
            } else {
                discard = true;
            }
        }
        if discard {
            self.work.edits.remove(&key);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(title(t, "输入与连线", 12.));
            if !frozen && button(ui, "画布连线", ButtonKind::Ghost).clicked() {
                start_connect = true;
            }
        });
        if info.inputs.is_empty() {
            for name in &node_reads {
                ui.horizontal(|ui| {
                    ui.label(name);
                    if !frozen
                        && icon_button(ui, icon::X, "断开此输入连线").clicked()
                    {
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
            if node_writes {
                ui.weak("changes · 代码 diff");
            }
            if node_kind == Kind::Command {
                ui.weak("log · 命令日志");
            }
            if node_kind == Kind::Human {
                ui.weak("constraints · 生效约束");
                ui.weak("comment · 备注 / 打回意见");
            }
        }
        if let Some(back) = &node_on_fail {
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
            self.canvas.connect_from = self.canvas.selected;
            self.status = "连线模式：点击画布中的目标节点建立连线，按 Esc 取消".into();
            return;
        }
        if edit_on_fail_edge
            && let Some(back) = &node_on_fail
        {
            self.canvas.selected = None;
            self.canvas.selected_edge = Some(canvas::SelectedEdge {
                from: id.clone(),
                to: back.goto.clone(),
                back: true,
            });
            return;
        }
        if let Some(target) = add_on_fail_target {
            let default_out = self
                .work
                .view
                .as_ref()
                .and_then(|v| v.workflow.node_outputs(&id).ok())
                .and_then(|outs| outs.into_iter().next())
                .unwrap_or_default();
            self.editors.connect = Some(roles::ConnectDialog {
                from: id.clone(),
                to: target,
                mode: roles::ConnectMode::Return,
                output: default_out,
                slot: String::new(),
                max: 2,
                send: Vec::new(),
            });
            return;
        }
        if detach_shared || clear_on_fail || delete_node || add_input_ref.is_some() || remove_input_ref.is_some() {
            let result = (|| -> Result<Option<String>> {
                let original = Workflow::load(&path)?;
                let mut updated = original.clone();
                if detach_shared {
                    updated.detach_role(&id)?;
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(Some(id.clone()));
                }
                if clear_on_fail {
                    updated.set_on_fail(&id, None)?;
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(Some(id.clone()));
                }
                if let Some(src) = add_input_ref {
                    updated.connect(&src, &id, None)?;
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(Some(id.clone()));
                }
                if let Some(src) = remove_input_ref {
                    if let Some((from_n, item)) = src.split_once('.')
                        && from_n != "run"
                    {
                        updated.disconnect(from_n, &id, Some(item))?;
                    } else {
                        let node_mut = updated.nodes.iter_mut().find(|n| n.id == id).unwrap();
                        node_mut.reads.retain(|r| r != &src);
                        node_mut.bind.retain(|_, v| v != &src);
                    }
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(Some(id.clone()));
                }
                if delete_node {
                    updated.remove_node(&id)?;
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(None);
                }
                Ok(Some(id.clone()))
            })();
            match result {
                Ok(keep) => {
                    self.work.edits.remove(&key);
                    let r = self.rescan().and_then(|_| self.load_workflow(path.clone(), None));
                    let r = match (r, keep) {
                        (Ok(()), Some(keep_id)) => {
                            let res = self.choose_node(&keep_id, false);
                            self.tab = Tab::Definition;
                            res
                        }
                        (other, _) => other,
                    };
                    if r.is_ok() {
                        self.status = "工作流已更新".into();
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
            return;
        }
        if edit || save {
            let result = (|| -> Result<()> {
                if save {
                    let original = Workflow::load(&path)?;
                    let mut updated = original.clone();
                    let draft = &self.work.edits[&key];
                    let body_update =
                        (node_role.is_none() && draft.body != *body).then(|| draft.body.clone());
                    let model_update = (draft.model != model).then(|| draft.model.clone());
                    let effort_update = agent
                        .filter(|a| draft.effort != a.effort)
                        .map(|_| draft.effort.clone());
                    let title_update = (draft.title != node_title).then(|| draft.title.clone());
                    let writes_update =
                        (node_role.is_none() && draft.writes != node_writes).then_some(draft.writes);
                    updated.edit_node_full(
                        &id,
                        NodeEdit {
                            title: title_update,
                            body: body_update,
                            model: model_update,
                            effort: effort_update,
                            writes: writes_update,
                            ..Default::default()
                        },
                    )?;
                    updated.save_checked(&path, Some(&original))?;
                    self.work.edits.remove(&key);
                }
                Ok(())
            })();
            let result = result
                .and_then(|_| self.load_workflow(path.clone(), None))
                .and_then(|_| self.choose_node(&id, false));
            if result.is_ok() && save {
                self.tab = Tab::Definition;
                self.status = "工作流已保存 · 新运行生效".into();
            }
            self.report(result);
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

    fn edge_editor(&mut self, ui: &mut Ui, edge: canvas::SelectedEdge) {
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
        if delete_edge || toggle_item.is_some() || update_return.is_some() {
            let keep_edge = !delete_edge;
            let res = (|| -> Result<bool> {
                let original = Workflow::load(&path)?;
                let mut updated = original.clone();
                if delete_edge {
                    if edge.back {
                        updated.set_on_fail(&edge.from, None)?;
                    } else {
                        updated.disconnect(&edge.from, &edge.to, None)?;
                    }
                    updated.save_checked(&path, Some(&original))?;
                    return Ok(false);
                }
                if let Some((out, add)) = toggle_item {
                    if add {
                        updated.connect(&format!("{}.{out}", edge.from), &edge.to, None)?;
                    } else {
                        updated.disconnect(&edge.from, &edge.to, Some(&out))?;
                    }
                    updated.save_checked(&path, Some(&original))?;
                    let still_exists = updated
                        .view()
                        .edges
                        .iter()
                        .any(|e| e.from == edge.from && e.to == edge.to && !e.back);
                    return Ok(still_exists);
                }
                if let Some(back) = update_return {
                    updated.set_on_fail(&edge.from, Some(back))?;
                    updated.save_checked(&path, Some(&original))?;
                }
                Ok(keep_edge)
            })();
            match res {
                Ok(still_selected) => {
                    let r = self.load_workflow(path, None);
                    if r.is_ok() {
                        self.canvas.selected_edge = still_selected.then_some(edge);
                        self.status = "连线已更新".into();
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        }
    }

    fn tabs(&mut self, ui: &mut Ui, (events, outputs): (Option<usize>, Option<usize>)) {
        let t = theme(ui.ctx());
        let narrow = ui.available_width() < 310.;
        ui.horizontal(|ui| {
            ui.add_space(4.);
            ui.spacing_mut().item_spacing.x = 4.;
            let standard = [
                (Tab::Chat, "对话", None),
                (Tab::Process, "Loop 过程", events),
                (Tab::Definition, "定义与产出", outputs),
            ];
            for (tab, name, count) in standard {
                let on = self.tab == tab;
                let color = if on { t.strong } else { t.fg };
                let p = ui.painter();
                let label = p.layout_no_wrap(name.to_owned(), FontId::proportional(13.), color);
                let badge = count
                    .filter(|_| !narrow || tab == Tab::Process)
                    .filter(|&n| n > 0)
                    .map(|n| p.layout_no_wrap(n.to_string(), FontId::proportional(11.), t.fg));
                let badge_width = badge.as_ref().map_or(0., |b| b.size().x + 12. + 6.);
                let (rect, response) = ui.allocate_exact_size(
                    vec2(label.size().x + badge_width + 12., PANEL_HEADER),
                    Sense::click(),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name)
                });
                focus_ring(ui, &response);
                let p = ui.painter();
                let text_left = rect.left() + 8.;
                p.galley(
                    pos2(text_left, rect.center().y - label.size().y / 2.),
                    label.clone(),
                    color,
                );
                if let Some(badge) = badge {
                    let chip = Rect::from_min_size(
                        pos2(text_left + label.size().x + 6., rect.center().y - 8.),
                        vec2(badge.size().x + 12., 16.),
                    );
                    p.rect_filled(chip, 8, t.chip);
                    p.galley(chip.center() - badge.size() / 2., badge, t.fg);
                }
                if on {
                    p.rect_filled(
                        Rect::from_min_max(
                            pos2(rect.left(), rect.bottom() - 1.),
                            rect.right_bottom(),
                        ),
                        0,
                        t.accent,
                    );
                }
                if response.clicked() {
                    self.tab = tab;
                }
            }
        });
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
