//! Desktop UI for the team Shared Node (Role) library plus workflow/node/edge creation modals.

use super::*;
use anyhow::Context;
use egui::{Align, Ui};
use std::collections::BTreeMap;
use weft::flow::{Give, Kind, Node, OnFail, Role, RoleUsage, Slot, Workflow};

#[derive(Clone)]
pub(super) struct GiveDraft {
    pub name: String,
    pub about: String,
    pub is_choice: bool,
    pub choices_csv: String,
}

#[derive(Clone)]
pub(super) struct SlotDraft {
    pub name: String,
    pub about: String,
    pub required: bool,
}

pub(super) struct RoleDraft {
    pub is_new: bool,
    pub id: String,
    pub version: String,
    pub publish_version: String,
    pub title: String,
    pub maintainer: String,
    pub summary: String,
    pub writes: bool,
    pub body: String,
    pub inputs: Vec<SlotDraft>,
    pub knowledge: Vec<SlotDraft>,
    pub gives: Vec<GiveDraft>,
    pub used_by: Vec<RoleUsage>,
    pub archived_versions: Vec<String>,
}

impl RoleDraft {
    pub(super) fn blank() -> Self {
        Self {
            is_new: true,
            id: String::new(),
            version: "1.0.0".into(),
            publish_version: "1.1.0".into(),
            title: String::new(),
            maintainer: String::new(),
            summary: String::new(),
            writes: false,
            body: "请清晰描述该节点的职责边界、工作方法、输入依据核对方式与输出要求。\n".into(),
            inputs: vec![SlotDraft {
                name: "requirement".into(),
                about: "任务输入要求".into(),
                required: true,
            }],
            knowledge: Vec::new(),
            gives: vec![GiveDraft {
                name: "result".into(),
                about: "本节点主要产出".into(),
                is_choice: false,
                choices_csv: String::new(),
            }],
            used_by: Vec::new(),
            archived_versions: Vec::new(),
        }
    }

    pub(super) fn from_role(
        role: &Role,
        used_by: Vec<RoleUsage>,
        archived_versions: Vec<String>,
    ) -> Self {
        let next_ver = bump_minor(&role.version);
        Self {
            is_new: false,
            id: role.id.clone(),
            version: role.version.clone(),
            publish_version: next_ver,
            title: role.title.clone(),
            maintainer: role.maintainer.clone(),
            summary: role.summary.clone(),
            writes: role.writes,
            body: role.body.clone(),
            inputs: role
                .inputs
                .iter()
                .map(|(k, s)| SlotDraft {
                    name: k.clone(),
                    about: s.about.clone(),
                    required: s.required,
                })
                .collect(),
            knowledge: role
                .knowledge
                .iter()
                .map(|(k, s)| SlotDraft {
                    name: k.clone(),
                    about: s.about.clone(),
                    required: s.required,
                })
                .collect(),
            gives: role
                .gives
                .iter()
                .map(|(k, g)| match g {
                    Give::Text(about) => GiveDraft {
                        name: k.clone(),
                        about: about.clone(),
                        is_choice: false,
                        choices_csv: String::new(),
                    },
                    Give::Choice { choices, about } => GiveDraft {
                        name: k.clone(),
                        about: about.clone(),
                        is_choice: true,
                        choices_csv: choices.join(", "),
                    },
                })
                .collect(),
            used_by,
            archived_versions,
        }
    }

    fn to_role(&self, pass: BTreeMap<String, String>, commands: Vec<String>) -> Result<Role> {
        let mut inputs = BTreeMap::new();
        for slot in &self.inputs {
            let name = slot.name.trim();
            if name.is_empty() {
                continue;
            }
            inputs.insert(
                name.to_owned(),
                Slot {
                    about: slot.about.trim().to_owned(),
                    required: slot.required,
                },
            );
        }
        let mut knowledge = BTreeMap::new();
        for slot in &self.knowledge {
            let name = slot.name.trim();
            if name.is_empty() {
                continue;
            }
            knowledge.insert(
                name.to_owned(),
                Slot {
                    about: slot.about.trim().to_owned(),
                    required: slot.required,
                },
            );
        }
        let mut gives = BTreeMap::new();
        for g in &self.gives {
            let name = g.name.trim();
            if name.is_empty() {
                continue;
            }
            let item = if g.is_choice {
                let choices: Vec<String> = g
                    .choices_csv
                    .split([',', '，'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                Give::Choice {
                    choices,
                    about: g.about.trim().to_owned(),
                }
            } else {
                Give::Text(g.about.trim().to_owned())
            };
            gives.insert(name.to_owned(), item);
        }
        Ok(Role {
            format: 1,
            id: self.id.trim().to_owned(),
            version: self.version.trim().to_owned(),
            title: self.title.trim().to_owned(),
            maintainer: self.maintainer.trim().to_owned(),
            summary: self.summary.trim().to_owned(),
            inputs,
            knowledge,
            gives,
            pass,
            writes: self.writes,
            commands,
            body: self.body.clone(),
        })
    }
}

fn bump_minor(version: &str) -> String {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() == 3
        && let Ok(minor) = parts[1].parse::<u64>()
    {
        return format!("{}.{}.0", parts[0], minor + 1);
    }
    format!("{version}-next")
}

pub(super) struct NewWorkflowDialog {
    pub name: String,
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NewNodeMode {
    Inline,
    FromRole,
}

pub(super) struct NewNodeDialog {
    pub mode: NewNodeMode,
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub writes: bool,
    pub body: String,
    pub give_name: String,
    pub give_about: String,
    pub reads: Vec<String>,
    // Shared role instantiation fields
    pub role_spec: String,
    pub bind: BTreeMap<String, String>,
    pub knowledge: BTreeMap<String, String>,
}

impl NewNodeDialog {
    pub(super) fn inline(default_read: Option<String>) -> Self {
        Self {
            mode: NewNodeMode::Inline,
            id: String::new(),
            title: String::new(),
            kind: Kind::Agent,
            writes: false,
            body: "阅读上游输入并完成本节点任务。\n".into(),
            give_name: "result".into(),
            give_about: "本节点输出正文".into(),
            reads: default_read.into_iter().collect(),
            role_spec: String::new(),
            bind: BTreeMap::new(),
            knowledge: BTreeMap::new(),
        }
    }

    pub(super) fn from_role(role: &Role, available: &[String]) -> Self {
        let mut bind = BTreeMap::new();
        let default_src = available
            .last()
            .cloned()
            .unwrap_or_else(|| "run.requirement".into());
        for (slot, def) in &role.inputs {
            if def.required {
                let pick = if slot == "requirement" {
                    "run.requirement".to_owned()
                } else {
                    default_src.clone()
                };
                bind.insert(slot.clone(), pick);
            }
        }
        let mut knowledge = BTreeMap::new();
        for (slot, def) in &role.knowledge {
            if def.required {
                knowledge.insert(slot.clone(), "AGENTS.md".into());
            }
        }
        Self {
            mode: NewNodeMode::FromRole,
            id: role.id.replace('-', "_"),
            title: role.title.clone(),
            kind: Kind::Agent,
            writes: role.writes,
            body: role.body.clone(),
            give_name: "result".into(),
            give_about: String::new(),
            reads: Vec::new(),
            role_spec: format!("{}@{}", role.id, role.version),
            bind,
            knowledge,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectMode {
    Data,
    Return,
}

pub(super) struct ConnectDialog {
    pub from: String,
    pub to: String,
    pub mode: ConnectMode,
    pub output: String,
    pub slot: String,
    pub max: u64,
    pub send: Vec<String>,
}

pub(super) struct ExtractRoleDialog {
    pub node_id: String,
    pub role_id: String,
    pub version: String,
}

#[derive(Default)]
pub(super) struct EditorModals {
    pub role_draft: Option<RoleDraft>,
    pub new_workflow: Option<NewWorkflowDialog>,
    pub new_node: Option<NewNodeDialog>,
    pub connect: Option<ConnectDialog>,
    pub extract_role: Option<ExtractRoleDialog>,
}

impl App {
    pub(super) fn open_role_editor(&mut self, id: &str) -> Result<()> {
        let project = self.project.as_deref().context("请先打开工程")?;
        let role = Role::load_current(project, id)?;
        let entry = self.work.roles.iter().find(|r| r.id == id);
        let used_by = entry.map(|e| e.used_by.clone()).unwrap_or_default();
        let archived = entry
            .map(|e| e.archived_versions.clone())
            .unwrap_or_default();
        self.editors.role_draft = Some(RoleDraft::from_role(&role, used_by, archived));
        self.layout.show(panel::PanelTab::Roles);
        Ok(())
    }

    pub(super) fn open_new_role_editor(&mut self) {
        self.editors.role_draft = Some(RoleDraft::blank());
        self.layout.show(panel::PanelTab::Roles);
    }

    pub(super) fn role_editor_panel(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let mut close = false;
        let mut save_in_place = false;
        let mut publish = false;
        let mut add_to_wf = false;
        let mut open_trial = false;
        let mut jump_workflow: Option<(PathBuf, String)> = None;
        let has_editable_wf = self.work.dir.is_some() && self.work.run_id.is_none();

        let Some(draft) = self.editors.role_draft.as_mut() else {
            return;
        };

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let heading = if draft.is_new {
                        "新建共享节点".to_owned()
                    } else {
                        format!("共享节点 · {}@{}", draft.id, draft.version)
                    };
                    ui.label(title(t, heading, 14.));
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if button(ui, "返回", ButtonKind::Ghost).clicked() {
                            close = true;
                        }
                    });
                });
            });
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("role_editor_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().text_edit_width = ui.available_width();

                        if draft.is_new {
                            ui.label(title(t, "节点标识 ID（英文/数字/-/_）", 12.));
                            ui.text_edit_singleline(&mut draft.id);
                        } else {
                            ui.weak(format!(
                                "roles/{}/ · 版本 {}",
                                draft.id, draft.version
                            ));
                        }
                        ui.label(title(t, "名称", 12.));
                        ui.text_edit_singleline(&mut draft.title);
                        ui.label(title(t, "一句话职责摘要", 12.));
                        ui.text_edit_singleline(&mut draft.summary);
                        ui.label(title(t, "维护者", 12.));
                        ui.text_edit_singleline(&mut draft.maintainer);
                        ui.checkbox(&mut draft.writes, "允许修改产品代码（writes）");

                        ui.add_space(6.);
                        ui.label(title(t, "节点提示词正文（role.md）", 12.));
                        ui.add(
                            egui::TextEdit::multiline(&mut draft.body)
                                .id_salt(("role_body", &draft.id))
                                .desired_width(f32::INFINITY)
                                .desired_rows(9),
                        );

                        ui.add_space(6.);
                        ui.horizontal(|ui| {
                            ui.label(title(t, "输入槽位（inputs）", 12.));
                            if button(ui, "+ 槽位", ButtonKind::Ghost).clicked() {
                                draft.inputs.push(SlotDraft {
                                    name: format!("input_{}", draft.inputs.len() + 1),
                                    about: "上游输入说明".into(),
                                    required: true,
                                });
                            }
                        });
                        let mut remove_input = None;
                        for (idx, slot) in draft.inputs.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut slot.name)
                                        .desired_width(78.)
                                        .hint_text("槽位名"),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut slot.about)
                                        .desired_width((ui.available_width() - 78.).max(60.))
                                        .hint_text("用途说明"),
                                );
                                ui.checkbox(&mut slot.required, "必填");
                                if icon_button(ui, icon::X, "删除槽位").clicked() {
                                    remove_input = Some(idx);
                                }
                            });
                        }
                        if let Some(idx) = remove_input {
                            draft.inputs.remove(idx);
                        }

                        ui.add_space(4.);
                        ui.horizontal(|ui| {
                            ui.label(title(t, "知识槽位（knowledge）", 12.));
                            if button(ui, "+ 知识", ButtonKind::Ghost).clicked() {
                                draft.knowledge.push(SlotDraft {
                                    name: format!("doc_{}", draft.knowledge.len() + 1),
                                    about: "项目规范文档说明".into(),
                                    required: false,
                                });
                            }
                        });
                        let mut remove_know = None;
                        for (idx, slot) in draft.knowledge.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut slot.name)
                                        .desired_width(78.)
                                        .hint_text("槽位名"),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut slot.about)
                                        .desired_width((ui.available_width() - 78.).max(60.))
                                        .hint_text("规范用途"),
                                );
                                ui.checkbox(&mut slot.required, "必填");
                                if icon_button(ui, icon::X, "删除知识槽位").clicked() {
                                    remove_know = Some(idx);
                                }
                            });
                        }
                        if let Some(idx) = remove_know {
                            draft.knowledge.remove(idx);
                        }

                        ui.add_space(4.);
                        ui.horizontal(|ui| {
                            ui.label(title(t, "产出定义（gives）", 12.));
                            if button(ui, "+ 产出", ButtonKind::Ghost).clicked() {
                                draft.gives.push(GiveDraft {
                                    name: format!("output_{}", draft.gives.len() + 1),
                                    about: "产出说明".into(),
                                    is_choice: false,
                                    choices_csv: String::new(),
                                });
                            }
                        });
                        let mut remove_give = None;
                        for (idx, g) in draft.gives.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut g.name)
                                        .desired_width(72.)
                                        .hint_text("字段名"),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut g.about)
                                        .desired_width((ui.available_width() - 78.).max(60.))
                                        .hint_text("产出说明"),
                                );
                                ui.checkbox(&mut g.is_choice, "枚举");
                                if icon_button(ui, icon::X, "删除产出").clicked() {
                                    remove_give = Some(idx);
                                }
                            });
                            if g.is_choice {
                                ui.add(
                                    egui::TextEdit::singleline(&mut g.choices_csv)
                                        .hint_text("枚举选项，逗号分隔，例如 pass, fail"),
                                );
                            }
                        }
                        if let Some(idx) = remove_give {
                            draft.gives.remove(idx);
                        }

                        ui.add_space(8.);
                        ui.horizontal_wrapped(|ui| {
                            let label = if draft.is_new {
                                "创建共享节点"
                            } else {
                                "保存当前版本"
                            };
                            if button(ui, label, ButtonKind::Primary).clicked() {
                                save_in_place = true;
                            }
                            if !draft.is_new && has_editable_wf
                                && button(ui, "加入当前工作流", ButtonKind::Secondary).clicked()
                            {
                                add_to_wf = true;
                            }
                            if !draft.is_new
                                && button(ui, "试跑对比台", ButtonKind::Ghost).clicked()
                            {
                                open_trial = true;
                            }
                        });

                        if !draft.is_new {
                            ui.add_space(6.);
                            ui.separator();
                            ui.label(title(t, "发布新版本（旧版自动归档）", 12.));
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut draft.publish_version)
                                        .desired_width(96.)
                                        .hint_text("例如 1.1.0"),
                                );
                                if button(ui, "发布新版本", ButtonKind::Secondary).clicked() {
                                    publish = true;
                                }
                            });
                            if !draft.archived_versions.is_empty() {
                                ui.weak(format!(
                                    "历史归档版本：{}",
                                    draft.archived_versions.join(" · ")
                                ));
                            }
                            ui.add_space(6.);
                            ui.label(title(t, "引用此节点的工作流", 12.));
                            if draft.used_by.is_empty() {
                                ui.weak("暂未被工作流引用");
                            } else {
                                for u in &draft.used_by {
                                    let text =
                                        format!("{} · {} ({})", u.workflow, u.node, u.version);
                                    if tag(ui, None, &text).clicked() {
                                        jump_workflow = Some((u.path.clone(), u.node.clone()));
                                    }
                                }
                            }
                        }
                    });
            });

        if close {
            self.editors.role_draft = None;
            return;
        }
        if let Some((path, node_id)) = jump_workflow {
            self.editors.role_draft = None;
            self.layout.show(panel::PanelTab::Workflow);
            let res = self
                .load_workflow(path, None)
                .and_then(|_| self.choose_node(&node_id, true));
            self.report(res);
            return;
        }
        if open_trial {
            self.open_trial_panel(None);
            return;
        }
        if add_to_wf
            && let Some(project) = self.project.as_deref()
            && let Some(draft) = &self.editors.role_draft
            && let Some(view) = &self.work.view
        {
            match Role::load_current(project, &draft.id) {
                Ok(role) => {
                    let avail = view.workflow.available_outputs(None);
                    self.editors.new_node = Some(NewNodeDialog::from_role(&role, &avail));
                }
                Err(e) => self.report(Err(e)),
            }
            return;
        }
        if save_in_place || publish {
            let res = (|| -> Result<String> {
                let project = self.project.as_deref().context("请先打开工程")?;
                let draft = self.editors.role_draft.as_ref().context("无角色草稿")?;
                let (pass, commands) = if draft.is_new {
                    (BTreeMap::new(), Vec::new())
                } else {
                    let existing = Role::load_current(project, &draft.id)?;
                    (existing.pass, existing.commands)
                };
                let mut role = draft.to_role(pass, commands)?;
                if draft.is_new {
                    Role::create(project, role.clone())?;
                } else if publish {
                    role.publish_new_version(project, draft.publish_version.trim())?;
                } else {
                    role.save_in_place(project)?;
                }
                Ok(role.id)
            })();
            match res {
                Ok(id) => {
                    let r = self.rescan().and_then(|_| self.open_role_editor(&id));
                    if r.is_ok() {
                        self.status = if publish {
                            format!("已发布共享节点 {id} 新版本")
                        } else {
                            format!("已保存共享节点 {id}")
                        };
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        }
    }

    pub(super) fn editor_modals(&mut self, ctx: &egui::Context) {
        self.new_workflow_modal(ctx);
        self.new_node_modal(ctx);
        self.connect_modal(ctx);
        self.extract_role_modal(ctx);
    }

    fn new_workflow_modal(&mut self, ctx: &egui::Context) {
        let Some(dlg) = self.editors.new_workflow.as_mut() else {
            return;
        };
        let mut open = true;
        let mut create = false;
        let mut cancel = false;
        egui::Window::new("新建空白工作流")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.)
            .show(ctx, |ui| {
                ui.label("工作流目录名（放入 workflows/<名称>/）");
                ui.text_edit_singleline(&mut dlg.name);
                ui.add_space(4.);
                ui.label("默认订阅模型（提供方/模型ID）");
                self.model_lists
                    .editor(ui, "auto", &mut dlg.model, &mut dlg.effort);
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if button(ui, "创建并打开", ButtonKind::Primary).clicked() {
                        create = true;
                    }
                    if button(ui, "取消", ButtonKind::Ghost).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }
        if create {
            let res = (|| -> Result<PathBuf> {
                let project = self.project.as_deref().context("请先打开工程")?;
                let dlg = self.editors.new_workflow.as_ref().unwrap();
                Workflow::create_blank(project, dlg.name.trim(), dlg.model.trim(), &dlg.effort)
            })();
            match res {
                Ok(dir) => {
                    self.editors.new_workflow = None;
                    self.editors.role_draft = None;
                    let r = self.rescan().and_then(|_| self.load_workflow(dir, None));
                    if r.is_ok() {
                        self.status = "已新建空白工作流 · 可自由增删节点与连线".into();
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        } else if !open {
            self.editors.new_workflow = None;
        }
    }

    fn new_node_modal(&mut self, ctx: &egui::Context) {
        if self.editors.new_node.is_none() {
            return;
        }
        let available = self
            .work
            .view
            .as_ref()
            .map(|v| v.workflow.available_outputs(None))
            .unwrap_or_else(|| vec!["run.requirement".into()]);
        let roles_list = self.work.roles.clone();
        let project = self.project.clone();

        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        let mut switched_role: Option<String> = None;

        egui::Window::new("向工作流添加节点")
            .open(&mut open)
            .collapsible(false)
            .default_width(460.)
            .show(ctx, |ui| {
                let dlg = self.editors.new_node.as_mut().unwrap();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut dlg.mode, NewNodeMode::Inline, "自由新建节点");
                    if !roles_list.is_empty() {
                        ui.selectable_value(
                            &mut dlg.mode,
                            NewNodeMode::FromRole,
                            "从共享节点库组合",
                        );
                    }
                });
                ui.separator();

                match dlg.mode {
                    NewNodeMode::Inline => {
                        ui.horizontal(|ui| {
                            ui.label("类型：");
                            ui.selectable_value(&mut dlg.kind, Kind::Agent, "Agent");
                            ui.selectable_value(&mut dlg.kind, Kind::Human, "人工确认");
                            ui.selectable_value(&mut dlg.kind, Kind::Command, "命令");
                        });
                        ui.horizontal(|ui| {
                            ui.label("节点 ID：");
                            ui.add(
                                egui::TextEdit::singleline(&mut dlg.id)
                                    .desired_width(130.)
                                    .hint_text("例如 analyze"),
                            );
                            ui.label("标题：");
                            ui.add(
                                egui::TextEdit::singleline(&mut dlg.title)
                                    .desired_width(150.)
                                    .hint_text("例如 需求分析"),
                            );
                        });
                        if dlg.kind == Kind::Agent {
                            ui.checkbox(&mut dlg.writes, "允许修改产品代码（writes）");
                            ui.horizontal(|ui| {
                                ui.label("主要产出名：");
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.give_name)
                                        .desired_width(100.),
                                );
                                ui.label("说明：");
                                ui.text_edit_singleline(&mut dlg.give_about);
                            });
                        }
                        ui.label("提示词 / 节点说明：");
                        ui.add(
                            egui::TextEdit::multiline(&mut dlg.body)
                                .desired_width(f32::INFINITY)
                                .desired_rows(5),
                        );
                        ui.label("上游输入连线（勾选后自动推导连线）：");
                        egui::ScrollArea::vertical()
                            .max_height(110.)
                            .show(ui, |ui| {
                                for src in &available {
                                    let mut checked = dlg.reads.iter().any(|r| r == src);
                                    if ui.checkbox(&mut checked, src).changed() {
                                        if checked {
                                            dlg.reads.push(src.clone());
                                        } else {
                                            dlg.reads.retain(|r| r != src);
                                        }
                                    }
                                }
                            });
                    }
                    NewNodeMode::FromRole => {
                        if dlg.role_spec.is_empty()
                            && let Some(first) = roles_list.first()
                        {
                            switched_role = Some(format!("{}@{}", first.id, first.version));
                        }
                        let current_spec = dlg.role_spec.clone();
                        egui::ComboBox::from_label("选择共享节点")
                            .selected_text(if current_spec.is_empty() {
                                "请选择…"
                            } else {
                                &current_spec
                            })
                            .show_ui(ui, |ui| {
                                for entry in &roles_list {
                                    let spec = format!("{}@{}", entry.id, entry.version);
                                    let label = format!("{} ({spec})", entry.title);
                                    if ui
                                        .selectable_label(current_spec == spec, label)
                                        .clicked()
                                    {
                                        switched_role = Some(spec);
                                    }
                                }
                            });
                        ui.horizontal(|ui| {
                            ui.label("节点 ID：");
                            ui.add(
                                egui::TextEdit::singleline(&mut dlg.id)
                                    .desired_width(130.)
                                    .hint_text("例如 review"),
                            );
                            ui.label("标题：");
                            ui.add(
                                egui::TextEdit::singleline(&mut dlg.title)
                                    .desired_width(150.),
                            );
                        });
                        if let Some(proj) = &project
                            && !dlg.role_spec.is_empty()
                            && let Ok(role) = Role::load_spec(proj, &dlg.role_spec)
                        {
                            if !role.inputs.is_empty() {
                                ui.add_space(4.);
                                ui.label("绑定输入槽位（自动生成连线）：");
                                for (slot, def) in &role.inputs {
                                    let cur = dlg
                                        .bind
                                        .get(slot)
                                        .cloned()
                                        .unwrap_or_else(|| "（不绑定）".into());
                                    ui.horizontal(|ui| {
                                        let req = if def.required { " *" } else { "" };
                                        ui.label(format!("{slot}{req}"));
                                        egui::ComboBox::from_id_salt(("slot_bind", slot))
                                            .selected_text(&cur)
                                            .show_ui(ui, |ui| {
                                                if !def.required
                                                    && ui
                                                        .selectable_label(
                                                            !dlg.bind.contains_key(slot),
                                                            "（不绑定）",
                                                        )
                                                        .clicked()
                                                {
                                                    dlg.bind.remove(slot);
                                                }
                                                for src in &available {
                                                    if ui
                                                        .selectable_label(cur == *src, src)
                                                        .clicked()
                                                    {
                                                        dlg.bind.insert(slot.clone(), src.clone());
                                                    }
                                                }
                                            });
                                    });
                                }
                            }
                            if !role.knowledge.is_empty() {
                                ui.add_space(4.);
                                ui.label("绑定项目规范文件（knowledge）：");
                                for (slot, def) in &role.knowledge {
                                    let req = if def.required { " *" } else { "" };
                                    ui.horizontal(|ui| {
                                        ui.label(format!("{slot}{req}"));
                                        let val = dlg.knowledge.entry(slot.clone()).or_default();
                                        ui.add(
                                            egui::TextEdit::singleline(val)
                                                .hint_text("例如 AGENTS.md"),
                                        );
                                    });
                                }
                            }
                        }
                    }
                }

                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if button(ui, "添加到工作流", ButtonKind::Primary).clicked() {
                        submit = true;
                    }
                    if button(ui, "取消", ButtonKind::Ghost).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }

        if let Some(spec) = switched_role
            && let Some(proj) = &project
            && let Ok(role) = Role::load_spec(proj, &spec)
        {
            self.editors.new_node = Some(NewNodeDialog::from_role(&role, &available));
            return;
        }
        if submit {
            let res = (|| -> Result<(PathBuf, String)> {
                let dir = self.work.dir.clone().context("请先打开工作流")?;
                let project = self.project.as_deref().context("请先打开工程")?;
                let dlg = self.editors.new_node.as_ref().unwrap();
                let original = Workflow::load(&dir)?;
                let mut updated = original.clone();
                let new_id = dlg.id.trim().to_owned();
                match dlg.mode {
                    NewNodeMode::Inline => {
                        let title = if dlg.title.trim().is_empty() {
                            new_id.clone()
                        } else {
                            dlg.title.trim().to_owned()
                        };
                        let mut node = Node::new(&new_id, title, dlg.kind);
                        node.reads = dlg.reads.clone();
                        node.writes = dlg.writes;
                        if dlg.kind == Kind::Agent && !dlg.give_name.trim().is_empty() {
                            node.gives.clear();
                            node.gives.insert(
                                dlg.give_name.trim().to_owned(),
                                Give::Text(dlg.give_about.trim().to_owned()),
                            );
                        }
                        updated.add_node(node, dlg.body.clone())?;
                    }
                    NewNodeMode::FromRole => {
                        let know: BTreeMap<String, String> = dlg
                            .knowledge
                            .iter()
                            .filter(|(_, v)| !v.trim().is_empty())
                            .map(|(k, v)| (k.clone(), v.trim().to_owned()))
                            .collect();
                        updated.add_role_node(
                            project,
                            &new_id,
                            Some(dlg.title.trim()),
                            &dlg.role_spec,
                            dlg.bind.clone(),
                            know,
                            None,
                        )?;
                    }
                }
                updated.save_checked(&dir, Some(&original))?;
                Ok((dir, new_id))
            })();
            match res {
                Ok((dir, id)) => {
                    self.editors.new_node = None;
                    self.editors.role_draft = None;
                    let r = self
                        .rescan()
                        .and_then(|_| self.load_workflow(dir, None))
                        .and_then(|_| self.choose_node(&id, true));
                    if r.is_ok() {
                        self.layout.show(panel::PanelTab::Workflow);
                        self.page = panel::Detail::Definition;
                        self.status = format!("已添加节点 {id}");
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        } else if !open {
            self.editors.new_node = None;
        }
    }

    fn connect_modal(&mut self, ctx: &egui::Context) {
        if self.editors.connect.is_none() {
            return;
        }
        let Some(view) = self.work.view.as_ref() else {
            self.editors.connect = None;
            return;
        };
        let (from_id, to_id) = {
            let dlg = self.editors.connect.as_ref().unwrap();
            (dlg.from.clone(), dlg.to.clone())
        };
        let from_outputs = view.workflow.node_outputs(&from_id).unwrap_or_default();
        let target_role_slots: Vec<String> = view
            .workflow
            .node(&to_id)
            .ok()
            .and_then(|n| n.role.as_deref())
            .and_then(|spec| self.project.as_deref().and_then(|p| Role::load_spec(p, spec).ok()))
            .map(|r| r.inputs.keys().cloned().collect())
            .unwrap_or_default();

        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new(format!("编辑连线 · {from_id} → {to_id}"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.)
            .show(ctx, |ui| {
                let dlg = self.editors.connect.as_mut().unwrap();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut dlg.mode, ConnectMode::Data, "数据流实线（输入依赖）");
                    ui.selectable_value(&mut dlg.mode, ConnectMode::Return, "失败回边虚线（on_fail）");
                });
                ui.separator();
                match dlg.mode {
                    ConnectMode::Data => {
                        if dlg.output.is_empty()
                            && let Some(first) = from_outputs.first()
                        {
                            dlg.output = first.clone();
                        }
                        egui::ComboBox::from_label("传递上游产出")
                            .selected_text(&dlg.output)
                            .show_ui(ui, |ui| {
                                for out in &from_outputs {
                                    ui.selectable_value(&mut dlg.output, out.clone(), out);
                                }
                            });
                        if !target_role_slots.is_empty() {
                            egui::ComboBox::from_label("绑定目标槽位（可选）")
                                .selected_text(if dlg.slot.is_empty() {
                                    "直接追加到 reads"
                                } else {
                                    &dlg.slot
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut dlg.slot,
                                        String::new(),
                                        "直接追加到 reads",
                                    );
                                    for slot in &target_role_slots {
                                        ui.selectable_value(&mut dlg.slot, slot.clone(), slot);
                                    }
                                });
                        }
                    }
                    ConnectMode::Return => {
                        ui.horizontal(|ui| {
                            ui.label("最多打回次数：");
                            ui.add(egui::DragValue::new(&mut dlg.max).range(1..=20));
                        });
                        ui.label("打回时带回的产出材料：");
                        for out in &from_outputs {
                            let full = format!("{from_id}.{out}");
                            let mut checked = dlg.send.iter().any(|s| s == &full);
                            if ui.checkbox(&mut checked, &full).changed() {
                                if checked {
                                    dlg.send.push(full);
                                } else {
                                    dlg.send.retain(|s| s != &full);
                                }
                            }
                        }
                    }
                }
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if button(ui, "确认连线", ButtonKind::Primary).clicked() {
                        submit = true;
                    }
                    if button(ui, "取消", ButtonKind::Ghost).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }
        if submit {
            let res = (|| -> Result<PathBuf> {
                let dir = self.work.dir.clone().context("请先打开工作流")?;
                let dlg = self.editors.connect.as_ref().unwrap();
                let original = Workflow::load(&dir)?;
                let mut updated = original.clone();
                match dlg.mode {
                    ConnectMode::Data => {
                        let full = format!("{}.{}", dlg.from, dlg.output);
                        let slot = (!dlg.slot.is_empty()).then_some(dlg.slot.as_str());
                        updated.connect(&full, &dlg.to, slot)?;
                    }
                    ConnectMode::Return => {
                        updated.set_on_fail(
                            &dlg.from,
                            Some(OnFail {
                                goto: dlg.to.clone(),
                                max: dlg.max.max(1),
                                send: dlg.send.clone(),
                            }),
                        )?;
                    }
                }
                updated.save_checked(&dir, Some(&original))?;
                Ok(dir)
            })();
            match res {
                Ok(dir) => {
                    self.editors.connect = None;
                    let r = self.load_workflow(dir, None);
                    if r.is_ok() {
                        self.status = "已更新节点连线".into();
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        } else if !open {
            self.editors.connect = None;
        }
    }

    fn extract_role_modal(&mut self, ctx: &egui::Context) {
        let Some(dlg) = self.editors.extract_role.as_mut() else {
            return;
        };
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new(format!("提取节点 {} 为共享节点", dlg.node_id))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.)
            .show(ctx, |ui| {
                ui.label("新共享节点 ID（将保存到 roles/<ID>/）");
                ui.text_edit_singleline(&mut dlg.role_id);
                ui.label("初始版本号");
                ui.text_edit_singleline(&mut dlg.version);
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if button(ui, "提取到共享节点库", ButtonKind::Primary).clicked() {
                        submit = true;
                    }
                    if button(ui, "取消", ButtonKind::Ghost).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }
        if submit {
            let res = (|| -> Result<String> {
                let project = self.project.as_deref().context("请先打开工程")?;
                let dir = self.work.dir.clone().context("请先打开工作流")?;
                let dlg = self.editors.extract_role.as_ref().unwrap();
                let wf = Workflow::load(&dir)?;
                let node = wf.node(&dlg.node_id)?;
                let (role, _) = weft::flow::extract_from_node(
                    &wf,
                    node,
                    dlg.role_id.trim(),
                    dlg.version.trim(),
                    project,
                )?;
                Ok(role.id)
            })();
            match res {
                Ok(id) => {
                    self.editors.extract_role = None;
                    let r = self.rescan().and_then(|_| self.open_role_editor(&id));
                    if r.is_ok() {
                        self.status = format!("已提取为共享节点 {id}，所有工作流均可复用");
                    }
                    self.report(r);
                }
                Err(e) => self.report(Err(e)),
            }
        } else if !open {
            self.editors.extract_role = None;
        }
    }
}
