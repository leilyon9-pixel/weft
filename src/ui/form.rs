//! The detail panel's form: every setting of the chosen node, changed in place.
//! Choices save at once; a text saves when its box loses the keyboard.

use super::*;
use anyhow::{Context, ensure};
use egui::{Response, Ui};
use std::collections::BTreeMap;
use weft::{
    effort,
    flow::{Give, Issue, Kind, Node, NodeEdit, OnFail, Part, Role, Workflow, find_roles_dir},
};

/// Attempts a return edge may be given.
const RETURNS: std::ops::RangeInclusive<u64> = 1..=20;

/// A text of a node being typed, saved when its box loses the keyboard.
pub(super) struct Typing {
    pub dir: PathBuf,
    pub node: String,
    pub field: Field,
    pub text: String,
    pub widget: egui::Id,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Title,
    Id,
    Body,
    Files,
    GiveName(String),
    GiveAbout(String),
    Choices(String),
    NewGive,
    /// The arguments of one command.
    Command(String),
    NewCommand,
    Timeout,
    Knowledge(String),
}

impl Field {
    fn label(&self) -> &'static str {
        match self {
            Self::Title => "标题",
            Self::Id => "ID",
            Self::Body => "正文",
            Self::Files => "文件",
            Self::GiveName(_) | Self::GiveAbout(_) | Self::Choices(_) | Self::NewGive => "产出",
            Self::Command(_) | Self::NewCommand => "命令定义",
            Self::Timeout => "超时",
            Self::Knowledge(_) => "知识来源",
        }
    }

    fn rows(&self) -> Option<usize> {
        match self {
            Self::Body => Some(7),
            Self::Files | Self::Command(_) => Some(2),
            _ => None,
        }
    }
}

/// An edit a control asked for, applied once the form is drawn.
type Apply = Box<dyn FnOnce(&mut Workflow) -> Result<()>>;
type Action = Option<(String, Apply)>;

fn act(
    action: &mut Action,
    label: String,
    apply: impl FnOnce(&mut Workflow) -> Result<()> + 'static,
) {
    *action = Some((label, Box::new(apply)));
}

/// Changes some settings of node `id`.
fn set(action: &mut Action, id: &str, what: &str, edit: NodeEdit) {
    let node = id.to_owned();
    act(action, format!("已改 {id} 的{what}"), move |w| {
        w.edit_node_full(&node, edit)
    });
}

/// The non-empty lines of a text.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What the save of a typed text does to the definition.
fn apply_text(w: &mut Workflow, id: &str, field: &Field, text: String) -> Result<()> {
    let node = w.node(id)?;
    let mut edit = NodeEdit::default();
    match field {
        Field::Title => edit.title = Some(text),
        Field::Body => edit.body = Some(text),
        Field::Id => return w.rename_node(id, text.trim()),
        Field::Files => {
            let mut files = lines(&text);
            for file in node.knowledge.values() {
                if !files.contains(file) {
                    files.push(file.clone());
                }
            }
            edit.files = Some(files);
        }
        Field::GiveName(old) => return w.rename_output(id, old, text.trim()),
        Field::GiveAbout(name) | Field::Choices(name) => {
            let mut gives = node.gives.clone();
            let give = gives.get_mut(name).context("这个产出已经不在了")?;
            let (mut about, mut choices) = match give.clone() {
                Give::Text(about) => (about, Vec::new()),
                Give::Choice { choices, about } => (about, choices),
            };
            if matches!(field, Field::GiveAbout(_)) {
                about = text;
            } else {
                choices = text
                    .split([',', '，'])
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            *give = if choices.is_empty() {
                Give::Text(about)
            } else {
                Give::Choice { choices, about }
            };
            edit.gives = Some(gives);
        }
        Field::NewGive => {
            return match text.trim() {
                "" => Ok(()),
                name => w.add_output(id, name),
            };
        }
        Field::Command(name) => {
            w.commands.insert(name.clone(), lines(&text));
            return Ok(());
        }
        Field::NewCommand => {
            let name = text.trim().to_owned();
            if name.is_empty() {
                return Ok(());
            }
            ensure!(!w.commands.contains_key(&name), "命令 {name} 已存在");
            // A shared role decides what its node may run.
            if node.role.is_none() {
                let kind = node.kind;
                let mut chosen = if kind == Kind::Command {
                    node.run.clone()
                } else {
                    node.commands.clone()
                };
                chosen.push(name.clone());
                if kind == Kind::Command {
                    edit.run = Some(chosen);
                } else {
                    edit.commands = Some(chosen);
                }
            }
            w.commands.insert(name, Vec::new());
        }
        Field::Timeout => {
            let minutes = text.trim().parse().context("超时请填正整数分钟")?;
            edit.timeout_minutes = Some(Some(minutes));
        }
        Field::Knowledge(slot) => {
            let mut knowledge = node.knowledge.clone();
            match text.trim() {
                "" => knowledge.remove(slot),
                file => knowledge.insert(slot.clone(), file.to_owned()),
            };
            edit.knowledge = Some(knowledge);
        }
    }
    w.edit_node_full(id, edit)
}

/// What is wrong with the node on show, told under the control concerned.
struct Notes {
    issues: Vec<Issue>,
    /// A text that was refused, and why.
    rejected: Option<(Field, String)>,
    /// The setting to scroll to.
    reveal: Option<Part>,
    node: String,
}

impl Notes {
    fn part(&mut self, ui: &mut Ui, part: Part) {
        let fail = theme(ui.ctx()).fail;
        let prefix = format!("节点 {}：", self.node);
        for issue in self.issues.iter().filter(|i| i.part == part) {
            let message = issue.message.strip_prefix(&prefix);
            let shown = ui.colored_label(fail, message.unwrap_or(&issue.message));
            if self.reveal.as_ref() == Some(&part) {
                // At once: there is nothing to follow by eye from another node.
                let none = egui::style::ScrollAnimation::none();
                shown.scroll_to_me_animation(Some(egui::Align::Center), none);
                self.reveal = None;
            }
        }
    }

    fn field(&self, ui: &mut Ui, field: &Field) {
        if let Some((_, why)) = self.rejected.as_ref().filter(|r| r.0 == *field) {
            let fail = theme(ui.ctx()).fail;
            ui.colored_label(fail, format!("未改{}：{why}", field.label()));
        }
    }

    /// Whether the section holding `parts` has to open for what is revealed.
    fn reveals(&self, parts: fn(&Part) -> bool) -> bool {
        self.reveal.as_ref().is_some_and(parts)
    }
}

/// A foldable group of settings, greyed out where nothing can be changed.
fn section(ui: &mut Ui, name: &str, readonly: bool, reveal: bool, body: impl FnOnce(&mut Ui)) {
    let t = theme(ui.ctx());
    egui::CollapsingHeader::new(title(t, name, 12.))
        .id_salt(("form", name))
        .default_open(true)
        .open(reveal.then_some(true))
        .show_unindented(ui, |ui| {
            if readonly {
                ui.disable();
            }
            body(ui);
        });
}

/// How often a return edge may send work back, and what goes with it. Returns
/// whether either changed.
pub(super) fn return_fields(ui: &mut Ui, outputs: &[String], back: &mut OnFail) -> bool {
    let t = theme(ui.ctx());
    let mut changed = false;
    ui.label(title(t, "最多打回次数", 12.));
    ui.horizontal(|ui| {
        if ui.button("−").clicked() && back.max > *RETURNS.start() {
            back.max -= 1;
            changed = true;
        }
        ui.label(format!("{} 次", back.max));
        if ui.button("+").clicked() && back.max < *RETURNS.end() {
            back.max += 1;
            changed = true;
        }
    });
    ui.label(title(t, "打回时带回的产出材料", 12.));
    for full in outputs {
        let mut checked = back.send.contains(full);
        if ui.checkbox(&mut checked, full).changed() {
            if checked {
                back.send.push(full.clone());
            } else {
                back.send.retain(|s| s != full);
            }
            changed = true;
        }
    }
    changed
}

/// The box for `field` of the node at `place` in the definition. Not told by
/// the node's ID: a click that ends the typing of a new ID would miss the box
/// it was meant for.
fn box_id(dir: &Path, place: Option<usize>, field: &Field) -> egui::Id {
    egui::Id::new((dir, place, field))
}

impl App {
    /// A box that saves once the keyboard leaves it.
    fn text_field(
        &mut self,
        ui: &mut Ui,
        node: &str,
        field: Field,
        current: &str,
        hint: &str,
    ) -> Response {
        let dir = self.work.dir.clone().unwrap_or_default();
        let widget = box_id(&dir, self.canvas.selected, &field);
        let mut text = match &self.work.typing {
            Some(typing) if typing.widget == widget => typing.text.clone(),
            _ => {
                // The box may have been another node's, and undoing in it must
                // not bring back that one's text.
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), widget) {
                    state.clear_undoer();
                    state.store(ui.ctx(), widget);
                }
                current.to_owned()
            }
        };
        let input = match field.rows() {
            None => egui::TextEdit::singleline(&mut text),
            Some(rows) => {
                if ui.memory(|m| m.has_focus(widget))
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
                {
                    ui.memory_mut(|m| m.surrender_focus(widget));
                }
                egui::TextEdit::multiline(&mut text).desired_rows(rows)
            }
        };
        let response = ui.add(
            input
                .id(widget)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
        if response.changed() {
            if self
                .work
                .typing
                .as_ref()
                .is_some_and(|t| t.widget != widget)
            {
                self.settle_typing();
            }
            self.work.typing = Some(Typing {
                dir,
                node: node.to_owned(),
                field,
                text,
                widget,
            });
        }
        response
    }

    /// Saves the text being typed, if any.
    pub(super) fn settle_typing(&mut self) {
        let Some(Typing {
            dir,
            node,
            field,
            text,
            ..
        }) = self.work.typing.take()
        else {
            return;
        };
        let (label, renames) = match &field {
            Field::Id if text.trim() != node => (
                format!("已把 {node} 改名为 {}", text.trim()),
                vec![(node.clone(), text.trim().to_owned())],
            ),
            _ => (format!("已改 {node} 的{}", field.label()), Vec::new()),
        };
        let result = self.change_in(&dir, &label, None, renames, |w| {
            apply_text(w, &node, &field, text)
        });
        if let Err(e) = result {
            self.work.rejected = Some((node, field, format!("{e:#}")));
            self.report(Err(e));
        }
    }

    pub(super) fn definition(&mut self, ui: &mut Ui) {
        let readonly = !self.editable();
        let run = self.work.run_id;
        let reveal = self.work.reveal.take();
        let Some(view) = &self.work.view else { return };
        let Ok(node) = view.workflow.node(&self.work.inspect.node) else {
            return;
        };
        let node = node.clone();
        let workflow = view.workflow.clone();
        let body = view.bodies.get(&node.id).cloned().unwrap_or_default();
        let id = node.id.clone();
        let session = self.session().filter(|_| !readonly);
        // Contexts and trials are read from disk.
        let held = session.is_some_and(|s| s.pending());
        let mut notes = Notes {
            issues: session.map_or_else(Vec::new, |s| {
                let mine = |i: &&Issue| i.node.as_ref().is_none_or(|n| *n == id);
                s.issues.iter().filter(mine).cloned().collect()
            }),
            rejected: self
                .work
                .rejected
                .as_ref()
                .filter(|r| r.0 == id)
                .map(|r| (r.1.clone(), r.2.clone())),
            reveal,
            node: id.clone(),
        };
        let mut action = None;
        if run.is_some() {
            ui.weak("运行快照 · 只读");
            if button(ui, "编辑源工作流", ButtonKind::Secondary).clicked() {
                let path = self.work.dir.clone().unwrap_or_default();
                let result = self
                    .load_workflow(path, None)
                    .and_then(|_| self.choose_node(&id, false));
                self.report(result);
                return;
            }
        }
        notes.part(ui, Part::Node);
        section(ui, "基本", readonly, false, |ui| {
            ui.weak("标题");
            let response = self.text_field(ui, &id, Field::Title, &node.title, "");
            if std::mem::take(&mut self.work.focus_title) {
                focus_all(ui, &response, &node.title);
            }
            notes.field(ui, &Field::Title);
            ui.weak("ID");
            self.text_field(ui, &id, Field::Id, &id, "");
            notes.field(ui, &Field::Id);
        });
        if node.kind == Kind::Agent {
            self.definition_actions(ui, &node, held);
            let open = notes.reveals(|p| *p == Part::Model);
            section(ui, "模型", readonly, open, |ui| {
                self.model_fields(ui, &workflow, &node, readonly, &mut action);
                notes.part(ui, Part::Model);
            });
        }
        let open = notes.reveals(|p| *p == Part::Body);
        section(ui, "正文", false, open, |ui| {
            if let Some(role) = &node.role {
                ui.weak(format!("来自共享角色 {role}，只读"));
                prose_block(ui, &id, &body);
            } else {
                ui.weak(format!("nodes/{id}.md"));
                self.text_field(ui, &id, Field::Body, &body, "");
                notes.field(ui, &Field::Body);
            }
            notes.part(ui, Part::Body);
        });
        if node.role.is_some() || node.kind == Kind::Agent {
            let open = notes.reveals(|p| matches!(p, Part::Bind(_) | Part::Knowledge(_)));
            section(ui, "共享节点", false, open, |ui| {
                self.shared_fields(
                    ui,
                    &workflow,
                    &node,
                    readonly,
                    held,
                    &mut notes,
                    &mut action,
                );
            });
        }
        if matches!(node.kind, Kind::Agent | Kind::Command) {
            section(ui, "权限", readonly || node.role.is_some(), false, |ui| {
                let mut writes = node.writes;
                if ui
                    .checkbox(&mut writes, "交付代码改动（writes）")
                    .changed()
                {
                    let edit = NodeEdit {
                        writes: Some(writes),
                        ..Default::default()
                    };
                    set(&mut action, &id, "代码改动交付", edit);
                }
                if let Some(role) = &node.role {
                    ui.weak(format!("来自共享角色 {role}"));
                }
            });
        }
        let open = notes.reveals(|p| *p == Part::Reads);
        section(ui, "输入", false, open, |ui| {
            self.input_fields(ui, &workflow, &node, readonly, &mut notes, &mut action);
        });
        let open = notes.reveals(|p| *p == Part::Gives);
        section(ui, "产出", false, open, |ui| {
            self.output_fields(ui, &node, readonly, &mut notes, &mut action);
        });
        if node.kind == Kind::Agent {
            self.pass_fields(ui, &node, readonly, &mut notes, &mut action);
        }
        if matches!(node.kind, Kind::Agent | Kind::Command) {
            let open = notes.reveals(|p| matches!(p, Part::Commands | Part::Command(_)));
            section(ui, "命令", readonly, open, |ui| {
                self.command_fields(ui, &workflow, &node, &mut notes, &mut action);
            });
            let open = notes.reveals(|p| *p == Part::Timeout);
            section(ui, "超时", readonly, open, |ui| {
                let mut limited = node.timeout_minutes.is_some();
                if ui.checkbox(&mut limited, "限制运行时间").changed() {
                    let edit = NodeEdit {
                        timeout_minutes: Some(limited.then_some(30)),
                        ..Default::default()
                    };
                    set(&mut action, &id, "超时", edit);
                }
                if let Some(minutes) = node.timeout_minutes {
                    ui.weak("分钟");
                    self.text_field(ui, &id, Field::Timeout, &minutes.to_string(), "");
                }
                notes.field(ui, &Field::Timeout);
                notes.part(ui, Part::Timeout);
            });
        }
        let open = notes.reveals(|p| *p == Part::Return);
        section(ui, "失败回边", readonly, open, |ui| {
            return_target(ui, &workflow, &node, &mut action);
            notes.part(ui, Part::Return);
        });
        if !readonly && workflow.nodes.len() > 1 {
            ui.add_space(10.);
            ui.separator();
            if button(ui, "删除此节点", ButtonKind::Ghost).clicked() {
                self.delete_node(&id);
                return;
            }
        }
        if let Some((label, apply)) = action {
            self.change(&label, apply);
        }
    }

    /// Looking at what the node would be sent, and trying it out.
    fn definition_actions(&mut self, ui: &mut Ui, node: &Node, held: bool) {
        let step = self
            .work
            .steps
            .iter()
            .find(|s| Some(s.id) == self.work.inspect.step && !s.before.is_empty())
            .map(|s| s.attempt)
            .filter(|_| self.work.run_id.is_some());
        let mut preview = false;
        let mut export = None;
        let mut open_trial = false;
        ui.add_enabled_ui(!held, |ui| {
            ui.horizontal_wrapped(|ui| {
                preview = button(ui, "预览发送上下文", ButtonKind::Ghost)
                    .on_disabled_hover_text("保存后可用")
                    .clicked();
                if step.is_some() {
                    if button(ui, "导出样例并试跑", ButtonKind::Secondary).clicked() {
                        export = Some(false);
                    }
                    if button(ui, "导出到工程 cases/", ButtonKind::Ghost)
                        .on_hover_text("将本步骤固定快照导出至 <工程>/cases/ 便于团队共享复验")
                        .clicked()
                    {
                        export = Some(true);
                    }
                } else {
                    open_trial = button(ui, "试跑对比台", ButtonKind::Ghost)
                        .on_disabled_hover_text("保存后可用")
                        .clicked();
                }
            });
        });
        if held {
            ui.weak("有未保存的改动，保存后可预览和试跑");
        }
        if let (Some(repo), Some(run), Some(attempt)) = (export, self.work.run_id, step) {
            let result = self.export_and_open_trial(run, &node.id, attempt, repo);
            self.report(result);
        }
        if open_trial {
            self.settle_typing();
            self.open_trial_panel(None);
        }
        if preview {
            self.settle_typing();
            let path = self.work.dir.clone().unwrap_or_default();
            let result = self.db.as_ref().context("运行库不可用").and_then(|db| {
                db.preview(&path, &node.id, self.work.run_id, self.project.as_deref())
            });
            match result {
                Ok(layers) => {
                    let text = format!(
                        "=== 引擎限制（system）===\n{}\n\n=== 角色正文 ===\n{}\n\n=== 本次绑定与材料 ===\n{}",
                        layers.system.trim_end(),
                        layers.role.trim_end(),
                        layers.bindings.trim_start()
                    );
                    self.detail = Some((format!("发送上下文预览 · {}", node.id), text));
                }
                Err(err) => self.report(Err(err)),
            }
        }
    }

    fn model_fields(
        &mut self,
        ui: &mut Ui,
        workflow: &Workflow,
        node: &Node,
        readonly: bool,
        action: &mut Action,
    ) {
        let agent = workflow.agent(node).ok().cloned();
        let id = &node.id;
        if readonly {
            if let Some(agent) = &agent {
                ui.label(&agent.model);
                ui.weak(format!("推理强度 · {}", effort::label(&agent.effort)));
            }
            return;
        }
        let Some(agent) = agent else { return };
        if workflow.has_default_agent() {
            let mut follow = !node.has_agent();
            if ui.checkbox(&mut follow, "跟随工作流默认").changed() {
                let edit = if follow {
                    NodeEdit {
                        default_agent: true,
                        ..Default::default()
                    }
                } else {
                    NodeEdit {
                        model: Some(agent.model.clone()),
                        effort: Some(agent.effort.clone()),
                        ..Default::default()
                    }
                };
                set(action, id, "模型", edit);
            }
        }
        let picking = self.work.picking.as_ref().filter(|p| p.0 == *id);
        let mut model = picking.map_or_else(|| agent.model.clone(), |p| p.1.clone());
        let mut level = agent.effort.clone();
        // The client the choice would be saved with.
        let executor = agent.executor_for(&model).to_owned();
        self.model_lists
            .editor(ui, &executor, &mut model, &mut level);
        if model.ends_with('/') {
            self.work.picking = Some((id.clone(), model));
            return;
        }
        self.work.picking = None;
        if model != agent.model || level != agent.effort {
            let edit = NodeEdit {
                model: (model != agent.model).then_some(model),
                effort: (level != agent.effort).then_some(level),
                ..Default::default()
            };
            set(action, id, "模型", edit);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn shared_fields(
        &mut self,
        ui: &mut Ui,
        workflow: &Workflow,
        node: &Node,
        readonly: bool,
        held: bool,
        notes: &mut Notes,
        action: &mut Action,
    ) {
        let id = node.id.clone();
        let Some(spec) = &node.role else {
            let extract = !readonly
                && ui
                    .add_enabled_ui(!held, |ui| {
                        button(ui, "提取为共享节点", ButtonKind::Ghost)
                            .on_disabled_hover_text("保存后可用")
                    })
                    .inner
                    .clicked();
            if extract {
                self.editors.extract_role = Some(roles::ExtractRoleDialog {
                    node_id: id.clone(),
                    role_id: id.replace('_', "-"),
                    version: "1.0.0".into(),
                });
            }
            return;
        };
        ui.label(format!("角色 {spec}"));
        let (role_id, version) = spec.split_once('@').unwrap_or((spec, ""));
        let role = self
            .work
            .dir
            .as_deref()
            .and_then(find_roles_dir)
            .context("找不到 roles/ 目录")
            .and_then(|roles| Role::load_version(&roles, role_id, version));
        let sources = workflow.available_outputs(Some(&id));
        ui.add_enabled_ui(!readonly, |ui| {
            let empty = BTreeMap::new();
            let (inputs, knowledge) = match &role {
                Ok(role) => (&role.inputs, &role.knowledge),
                Err(e) => {
                    let why = format!("{e:#}");
                    if !readonly {
                        ui.colored_label(theme(ui.ctx()).fail, why);
                    }
                    (&empty, &empty)
                }
            };
            // Slots filled that the role does not declare are listed too.
            let slots: std::collections::BTreeSet<&String> =
                inputs.keys().chain(node.bind.keys()).collect();
            for slot in slots {
                let need = match inputs.get(slot) {
                    Some(def) if def.required => format!("{}（必填）", def.about),
                    Some(def) => def.about.clone(),
                    None => "角色没有这个槽位".into(),
                };
                ui.weak(format!("输入 {slot} · {need}"));
                let bound = node.bind.get(slot);
                let mut pick = bound.cloned();
                egui::ComboBox::from_id_salt(("bind", slot))
                    .icon(caret)
                    .width(ui.available_width())
                    .selected_text(bound.map_or("未绑定", String::as_str))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut pick, None, "未绑定");
                        for source in &sources {
                            ui.selectable_value(&mut pick, Some(source.clone()), source);
                        }
                    });
                if pick.as_ref() != bound {
                    let mut bind = node.bind.clone();
                    match pick {
                        Some(source) => bind.insert(slot.clone(), source),
                        None => bind.remove(slot),
                    };
                    let edit = NodeEdit {
                        bind: Some(bind),
                        ..Default::default()
                    };
                    set(action, &id, "输入绑定", edit);
                }
                notes.part(ui, Part::Bind(slot.clone()));
            }
            let slots: std::collections::BTreeSet<&String> =
                knowledge.keys().chain(node.knowledge.keys()).collect();
            for slot in slots {
                let need = match knowledge.get(slot) {
                    Some(def) if def.required => format!("{}（必填）", def.about),
                    Some(def) => def.about.clone(),
                    None => "角色没有这个槽位".into(),
                };
                ui.weak(format!("知识 {slot} · {need}"));
                let file = node.knowledge.get(slot).map_or("", String::as_str);
                let field = Field::Knowledge(slot.clone());
                self.text_field(ui, &id, field.clone(), file, "工程内的文件路径");
                notes.field(ui, &field);
                notes.part(ui, Part::Knowledge(slot.clone()));
            }
        });
        if readonly {
            return;
        }
        let mut detach = false;
        ui.horizontal_wrapped(|ui| {
            if button(ui, "打开共享节点编辑", ButtonKind::Secondary).clicked() {
                let result = self.open_role_editor(role_id);
                self.report(result);
            }
            detach = button(ui, "转为本地副本自由编辑", ButtonKind::Ghost).clicked();
        });
        if detach {
            act(action, format!("已转为本地副本 {id}"), move |w| {
                w.detach_role(&id)
            });
        }
    }

    fn input_fields(
        &mut self,
        ui: &mut Ui,
        workflow: &Workflow,
        node: &Node,
        readonly: bool,
        notes: &mut Notes,
        action: &mut Action,
    ) {
        let id = node.id.clone();
        if !readonly && button(ui, "连线到", ButtonKind::Ghost).clicked() {
            self.perform(edit::Command::ConnectFrom(id.clone()));
        }
        if self.work.inspect.inputs.is_empty() {
            for name in &node.reads {
                let slot = node.bind.iter().find(|(_, v)| *v == name);
                ui.horizontal_wrapped(|ui| {
                    ui.label(name);
                    if let Some((slot, _)) = slot {
                        ui.weak(format!("槽位 {slot}"));
                    } else if !readonly && icon_button(ui, icon::X, "断开此输入连线").clicked()
                    {
                        let (source, node) = (name.clone(), id.clone());
                        act(action, format!("已断开 {name} → {id}"), move |w| {
                            let mut reads = w.node(&node)?.reads.clone();
                            reads.retain(|r| *r != source);
                            let edit = NodeEdit {
                                reads: Some(reads),
                                ..Default::default()
                            };
                            w.edit_node_full(&node, edit)
                        });
                    }
                });
            }
        }
        for input in &self.work.inspect.inputs {
            let from = weft::flow::source_label(input, &self.work.steps);
            let fp = weft::flow::short_fingerprint(&input.fingerprint);
            let suffix = if input.feedback { " · 打回" } else { "" };
            let label = format!("{} ← {from}{suffix}", input.name);
            let hover = format!(
                "来源：{from}{suffix}\n指纹：{}\n路径：{}",
                input.fingerprint,
                input.path.display()
            );
            inspector::file_button(ui, &label, &input.path, &hover, &mut self.detail);
            ui.weak(format!("  {fp}"));
        }
        if !readonly {
            egui::ComboBox::from_id_salt("add_input")
                .icon(caret)
                .selected_text("+ 添加上游输入连线")
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for source in workflow.available_outputs(Some(&id)) {
                        if node.reads.contains(&source) {
                            continue;
                        }
                        // One that would close a cycle is greyed out.
                        let refusal = workflow.clone().connect(&source, &id, None).err();
                        let item = ui.add_enabled(
                            refusal.is_none(),
                            egui::SelectableLabel::new(false, &source),
                        );
                        let item = match &refusal {
                            Some(why) => item.on_disabled_hover_text(format!("{why:#}")),
                            None => item,
                        };
                        if item.clicked() {
                            let node = id.clone();
                            act(action, format!("已连接 {source} → {id}"), move |w| {
                                w.connect(&source, &node, None)
                            });
                        }
                    }
                });
        }
        notes.part(ui, Part::Reads);
        if node.kind != Kind::Agent {
            return;
        }
        ui.add_enabled_ui(!readonly, |ui| {
            ui.weak("文件（每行一个工程内路径）");
            let mut own = Vec::new();
            for file in &node.files {
                match node.knowledge.iter().find(|(_, v)| *v == file) {
                    Some((slot, _)) => {
                        ui.weak(format!("{file} · 来自知识槽位 {slot}"));
                    }
                    None => own.push(file.as_str()),
                }
            }
            self.text_field(ui, &id, Field::Files, &own.join("\n"), "");
            notes.field(ui, &Field::Files);
        });
    }

    fn output_fields(
        &mut self,
        ui: &mut Ui,
        node: &Node,
        readonly: bool,
        notes: &mut Notes,
        action: &mut Action,
    ) {
        let id = node.id.clone();
        for output in &self.work.inspect.outputs {
            let fp = weft::flow::short_fingerprint(&output.fingerprint);
            let label = format!("{} · {fp}", output.name);
            let hover = format!(
                "指纹：{}\n路径：{}",
                output.fingerprint,
                output.path.display()
            );
            inspector::file_button(ui, &label, &output.path, &hover, &mut self.detail);
        }
        if node.kind == Kind::Agent {
            ui.add_enabled_ui(!readonly && node.role.is_none(), |ui| {
                if let Some(role) = &node.role {
                    ui.weak(format!("来自共享角色 {role}"));
                }
                for (name, give) in &node.gives {
                    let (about, choices) = match give {
                        Give::Text(about) => (about.as_str(), String::new()),
                        Give::Choice { choices, about } => (about.as_str(), choices.join(", ")),
                    };
                    ui.weak("名称");
                    let field = Field::GiveName(name.clone());
                    self.text_field(ui, &id, field.clone(), name, "");
                    notes.field(ui, &field);
                    ui.weak("说明");
                    self.text_field(ui, &id, Field::GiveAbout(name.clone()), about, "");
                    ui.weak("可选值（逗号分隔，留空为文本）");
                    self.text_field(ui, &id, Field::Choices(name.clone()), &choices, "");
                    if button(ui, "删除产出", ButtonKind::Ghost).clicked() {
                        let mut gives = node.gives.clone();
                        gives.remove(name);
                        let edit = NodeEdit {
                            gives: Some(gives),
                            ..Default::default()
                        };
                        set(action, &id, "产出", edit);
                    }
                    ui.separator();
                }
                if !readonly && node.role.is_none() {
                    ui.weak("新增产出");
                    self.text_field(ui, &id, Field::NewGive, "", "产出名称");
                    notes.field(ui, &Field::NewGive);
                }
            });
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
        notes.part(ui, Part::Gives);
    }

    fn pass_fields(
        &mut self,
        ui: &mut Ui,
        node: &Node,
        readonly: bool,
        notes: &mut Notes,
        action: &mut Action,
    ) {
        let choices = |name: &str| match node.gives.get(name) {
            Some(Give::Choice { choices, .. }) => choices.as_slice(),
            _ => &[],
        };
        // A condition left over from a changed output stays listed to be cleared.
        let names: std::collections::BTreeSet<&String> = node
            .gives
            .keys()
            .filter(|name| !choices(name).is_empty())
            .chain(node.pass.keys())
            .collect();
        if names.is_empty() {
            return;
        }
        let open = notes.reveals(|p| *p == Part::Pass);
        let frozen = readonly || node.role.is_some();
        section(ui, "通过条件", frozen, open, |ui| {
            if let Some(role) = &node.role {
                ui.weak(format!("来自共享角色 {role}"));
            }
            for name in names {
                ui.weak(name.as_str());
                let current = node.pass.get(name);
                let mut pick = current.cloned();
                egui::ComboBox::from_id_salt(("pass", name))
                    .icon(caret)
                    .width(ui.available_width())
                    .selected_text(current.map_or("不要求", String::as_str))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut pick, None, "不要求");
                        for choice in choices(name) {
                            ui.selectable_value(&mut pick, Some(choice.clone()), choice);
                        }
                    });
                if pick.as_ref() != current {
                    let mut pass = node.pass.clone();
                    match pick {
                        Some(value) => pass.insert(name.clone(), value),
                        None => pass.remove(name),
                    };
                    let edit = NodeEdit {
                        pass: Some(pass),
                        ..Default::default()
                    };
                    set(action, &node.id, "通过条件", edit);
                }
            }
            notes.part(ui, Part::Pass);
        });
    }

    fn command_fields(
        &mut self,
        ui: &mut Ui,
        workflow: &Workflow,
        node: &Node,
        notes: &mut Notes,
        action: &mut Action,
    ) {
        let id = node.id.clone();
        let runs = node.kind == Kind::Command;
        let chosen = if runs { &node.run } else { &node.commands };
        let names: std::collections::BTreeSet<&String> =
            workflow.commands.keys().chain(chosen).collect();
        if let Some(role) = &node.role {
            ui.weak(format!("可用命令来自共享角色 {role}"));
        }
        for &name in &names {
            let mut on = chosen.contains(name);
            let check = ui.add_enabled(node.role.is_none(), egui::Checkbox::new(&mut on, name));
            if check.changed() {
                // A new one runs after those already chosen.
                let mut list = chosen.clone();
                if on {
                    list.push(name.clone());
                } else {
                    list.retain(|c| c != name);
                }
                let mut edit = NodeEdit::default();
                if runs {
                    edit.run = Some(list);
                } else {
                    edit.commands = Some(list);
                }
                set(action, &id, "命令", edit);
            }
        }
        notes.part(ui, Part::Commands);
        ui.weak("命令定义 · 参数一行一个");
        for name in names {
            let users = workflow
                .nodes
                .iter()
                .filter(|n| n.run.contains(name) || n.commands.contains(name))
                .count();
            ui.weak(format!("{name} · {users} 个节点使用"));
            let defined = workflow.commands.get(name);
            let argv = defined.map_or_else(String::new, |argv| argv.join("\n"));
            let hint = if defined.is_some() {
                ""
            } else {
                "未定义，在此填写"
            };
            let field = Field::Command(name.clone());
            self.text_field(ui, &id, field.clone(), &argv, hint);
            notes.field(ui, &field);
            notes.part(ui, Part::Command(name.clone()));
        }
        ui.weak("新建命令");
        self.text_field(ui, &id, Field::NewCommand, "", "命令名称");
        notes.field(ui, &Field::NewCommand);
    }
}

/// Where the node sends its work back to when it does not pass.
fn return_target(ui: &mut Ui, workflow: &Workflow, node: &Node, action: &mut Action) {
    let id = &node.id;
    let mut targets = vec![id.clone()];
    targets.extend(
        workflow
            .upstream(node)
            .into_iter()
            .filter(|n| n != id)
            .map(str::to_owned),
    );
    let current = node.on_fail.as_ref();
    let mut goto = current.map(|b| b.goto.clone());
    egui::ComboBox::from_id_salt("goto")
        .icon(caret)
        .width(ui.available_width())
        .selected_text(match &goto {
            Some(target) => format!("打回至 → {target}"),
            None => "不设失败回边".into(),
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut goto, None, "不设失败回边");
            for target in &targets {
                let label = format!("打回至 → {target}");
                ui.selectable_value(&mut goto, Some(target.clone()), label);
            }
        });
    let mut next = goto.map(|goto| OnFail {
        goto,
        max: current.map_or(2, |b| b.max),
        send: current.map_or_else(Vec::new, |b| b.send.clone()),
    });
    if let Some(back) = &mut next {
        let outputs: Vec<String> = workflow
            .node_outputs(id)
            .unwrap_or_default()
            .into_iter()
            .map(|out| format!("{id}.{out}"))
            .collect();
        return_fields(ui, &outputs, back);
    }
    let same = match (current, &next) {
        (Some(a), Some(b)) => a.goto == b.goto && a.max == b.max && a.send == b.send,
        (a, b) => a.is_none() && b.is_none(),
    };
    if !same {
        let node = id.clone();
        act(action, format!("已改 {id} 的失败回边"), move |w| {
            w.set_on_fail(&node, next)
        });
    }
}

/// Puts the keyboard in a box with its whole text chosen.
fn focus_all(ui: &mut Ui, response: &Response, text: &str) {
    response.request_focus();
    response.scroll_to_me(None);
    let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            end,
        )));
    state.store(ui.ctx(), response.id);
}

#[cfg(test)]
mod tests {
    use super::super::canvas::tests::{at, window};
    use super::super::probe::Probe;
    use super::*;
    use egui::{Key, Modifiers, vec2};
    use std::path::Path;

    fn disk(dir: &Path) -> Workflow {
        Workflow::load(dir).unwrap()
    }

    /// Chooses a node with the whole form on screen.
    fn open(ui: &mut Probe, app: &mut App, id: &str) {
        app.layout.max = false;
        ui.size = vec2(1180., 760.);
        // With nothing chosen the canvas has the whole panel.
        app.canvas.selected = None;
        ui.settle(app);
        app.canvas.fit();
        ui.settle(app);
        let card = at(app, id);
        ui.click(app, card);
        assert_eq!(app.canvas.selected_id(), Some(id));
        app.layout.max = true;
        ui.size = vec2(1180., 4000.);
        ui.settle(app);
    }

    /// Puts the keyboard in a box and replaces what it holds, still typing.
    fn write(ui: &mut Probe, app: &mut App, ctx: &egui::Context, field: Field, text: &str) {
        let dir = app.work.dir.clone().unwrap();
        let widget = box_id(&dir, app.canvas.selected, &field);
        ctx.memory_mut(|m| m.request_focus(widget));
        ui.settle(app);
        assert!(ctx.memory(|m| m.has_focus(widget)), "{:?}", ui.labels());
        ui.key(app, Key::A, Modifiers::COMMAND);
        ui.type_text(app, text);
    }

    /// The same, then leaves the box.
    fn fill(ui: &mut Probe, app: &mut App, ctx: &egui::Context, field: Field, text: &str) {
        let multiline = field.rows().is_some();
        write(ui, app, ctx, field, text);
        let modifiers = match multiline {
            true => Modifiers::COMMAND,
            false => Modifiers::NONE,
        };
        ui.key(app, Key::Enter, modifiers);
    }

    #[track_caller]
    fn click(ui: &mut Probe, app: &mut App, text: &str) {
        let spot = ui.find(|shown, _| shown == text);
        ui.click(app, spot);
    }

    /// The text `wanted` below the heading `after`, in the form.
    #[track_caller]
    fn click_below(ui: &mut Probe, app: &mut App, after: &str, text: &str) {
        let heading = ui.find(|shown, _| shown == after);
        let spot = ui.find(|shown, at| shown == text && at.y > heading.y);
        ui.click(app, spot);
    }

    #[test]
    fn every_setting_is_changed_in_place() -> Result<()> {
        let (_repo, dir, ctx, mut app, mut ui) = window()?;
        let node = |id: &str| disk(&dir).node(id).unwrap().clone();
        open(&mut ui, &mut app, "implement");

        fill(&mut ui, &mut app, &ctx, Field::Title, "动手做");
        assert_eq!(node("implement").title, "动手做", "{}", app.status);
        fill(&mut ui, &mut app, &ctx, Field::Body, "照方案改。");
        let body = std::fs::read_to_string(dir.join("nodes/implement.md"))?;
        assert_eq!(body, "照方案改。");

        // Dropping the diff that others read is held, and nothing is tried out
        // against the old definition meanwhile.
        click(&mut ui, &mut app, "交付代码改动（writes）");
        assert!(app.session().context("会话")?.pending(), "{}", app.status);
        assert!(node("implement").writes);
        assert!(ui.shows("保存后可预览和试跑"), "{:?}", ui.labels());
        click(&mut ui, &mut app, "预览发送上下文");
        click(&mut ui, &mut app, "试跑对比台");
        assert!(app.detail.is_none() && !app.trial.open);
        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert!(!app.session().context("会话")?.pending(), "{}", app.status);
        click(&mut ui, &mut app, "预览发送上下文");
        assert!(app.detail.take().is_some(), "{}", app.status);
        ui.settle(&mut app);

        fill(&mut ui, &mut app, &ctx, Field::Files, "a.md\nb.md");
        assert_eq!(node("implement").files, ["a.md", "b.md"]);

        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::GiveAbout("summary".into()),
            "小结",
        );
        fill(&mut ui, &mut app, &ctx, Field::NewGive, "verdict");
        assert!(
            node("implement").gives.contains_key("verdict"),
            "{}",
            app.status
        );
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::Choices("verdict".into()),
            "pass, fail",
        );
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::GiveAbout("verdict".into()),
            "结论",
        );
        let Some(Give::Choice { choices, about }) = node("implement").gives.remove("verdict")
        else {
            panic!("{}", app.status);
        };
        assert_eq!(
            (choices, about.as_str()),
            (vec!["pass".into(), "fail".into()], "结论")
        );
        click_below(&mut ui, &mut app, "通过条件", "不要求");
        click(&mut ui, &mut app, "pass");
        assert_eq!(node("implement").pass["verdict"], "pass", "{}", app.status);
        // Renaming an output takes what names it along.
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::GiveName("commit_message".into()),
            "message",
        );
        assert!(node("commit").reads.contains(&"implement.message".into()));
        assert_eq!(disk(&dir).commands["commit"][3], "{implement.message}");

        fill(&mut ui, &mut app, &ctx, Field::Timeout, "15");
        assert_eq!(node("implement").timeout_minutes, Some(15));
        click(&mut ui, &mut app, "限制运行时间");
        assert_eq!(node("implement").timeout_minutes, None);

        click_below(&mut ui, &mut app, "命令", "stage");
        assert_eq!(node("implement").commands, ["build", "test", "stage"]);
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::Command("stage".into()),
            "git\nstatus",
        );
        assert_eq!(disk(&dir).commands["stage"], ["git", "status"]);

        click(&mut ui, &mut app, "不设失败回边");
        click(&mut ui, &mut app, "打回至 → plan");
        let back = node("implement").on_fail.context("没有回边")?;
        assert_eq!((back.goto.as_str(), back.max), ("plan", 2));
        click(&mut ui, &mut app, "+");
        click_below(
            &mut ui,
            &mut app,
            "打回时带回的产出材料",
            "implement.summary",
        );
        let back = node("implement").on_fail.context("没有回边")?;
        assert_eq!((back.max, back.send), (3, vec!["implement.summary".into()]));

        click(&mut ui, &mut app, "跟随工作流默认");
        assert!(node("implement").has_agent(), "{}", app.status);
        click(&mut ui, &mut app, "跟随工作流默认");
        assert!(!node("implement").has_agent(), "{}", app.status);

        click_below(&mut ui, &mut app, "输入", "+ 添加上游输入连线");
        click(&mut ui, &mut app, "approve.comment");
        assert!(node("implement").reads.contains(&"approve.comment".into()));
        Ok(())
    }

    #[test]
    fn a_click_that_ends_typing_an_id_reaches_the_box_it_is_on() -> Result<()> {
        let (_repo, dir, ctx, mut app, mut ui) = window()?;
        open(&mut ui, &mut app, "plan");
        let title = disk(&dir).node("plan")?.title.clone();
        write(&mut ui, &mut app, &ctx, Field::Id, "design");
        let label = ui.find(|text, _| text == "标题");
        let spot = ui.find(|text, at| text == title && at.y > label.y);
        ui.click(&mut app, spot);
        assert!(disk(&dir).node("design").is_ok(), "{}", app.status);
        ui.key(&mut app, Key::A, Modifiers::COMMAND);
        ui.type_text(&mut app, "新标题");
        ui.key(&mut app, Key::Enter, Modifiers::NONE);
        assert_eq!(disk(&dir).node("design")?.title, "新标题");
        Ok(())
    }

    #[test]
    fn undoing_in_a_box_never_brings_text_of_another_node() -> Result<()> {
        let (_repo, dir, ctx, mut app, mut ui) = window()?;
        let nodes = disk(&dir).nodes;
        let last = nodes.last().context("节点")?.clone();
        // A node added after the last one takes its place once that is gone.
        app.perform(edit::Command::Copy(last.id.clone()));
        ui.settle(&mut app);
        let copy = app.canvas.selected_id().context("副本")?.to_owned();
        fill(&mut ui, &mut app, &ctx, Field::Title, "副本");
        app.layout.max = true;
        ui.size = vec2(1180., 4000.);
        app.choose_node(&last.id, false)?;
        ui.settle(&mut app);
        fill(&mut ui, &mut app, &ctx, Field::Title, "前一个节点");
        app.perform(edit::Command::Delete(last.id.clone()));
        ui.settle(&mut app);
        assert!(disk(&dir).node(&last.id).is_err(), "{}", app.status);
        app.choose_node(&copy, false)?;
        ui.settle(&mut app);
        write(&mut ui, &mut app, &ctx, Field::Title, "改过");
        for _ in 0..5 {
            ui.key(&mut app, Key::Z, Modifiers::COMMAND);
            let typing = app.work.typing.as_ref().context("输入")?;
            assert!(["副本", "改过"].contains(&typing.text.as_str()), "{}", typing.text);
        }
        Ok(())
    }

    #[test]
    fn a_new_id_takes_everything_along_and_back() -> Result<()> {
        let (repo, dir, ctx, mut app, mut ui) = window()?;
        move_to_layout(&dir)?;
        app.rescan()?;
        ui.settle(&mut app);
        let db = app.db.as_ref().context("运行库")?;
        let scope = weft::flow::Scope::Node {
            project: app.project.clone().context("工程")?,
            workflow: dir.clone(),
            run_id: None,
            node_id: "plan".into(),
        };
        let talk = db.create_conversation(&scope, "聊方案", None, None, None)?.id;
        let talks_about = |app: &App| match app.db.as_ref().unwrap().conversation(talk) {
            Ok(c) => match c.scope {
                weft::flow::Scope::Node { node_id, .. } => node_id,
                _ => String::new(),
            },
            Err(e) => e.to_string(),
        };
        open(&mut ui, &mut app, "plan");
        app.open_node_chat("plan".into())?;
        app.layout.max = true;
        ui.settle(&mut app);

        fill(&mut ui, &mut app, &ctx, Field::Id, "check");
        assert!(ui.shows("未改ID：节点 check 已存在"), "{:?}", ui.labels());
        assert!(disk(&dir).node("plan").is_ok());

        fill(&mut ui, &mut app, &ctx, Field::Id, "design");
        assert_eq!(app.canvas.selected_id(), Some("design"), "{}", app.status);
        assert!(disk(&dir).node("plan").is_err());
        assert!(dir.join("nodes/design.md").exists());
        assert!(!dir.join("nodes/plan.md").exists());
        let approve = disk(&dir).node("approve")?.clone();
        assert!(approve.reads.contains(&"design.plan".into()));
        assert_eq!(approve.on_fail.context("回边")?.goto, "design");
        assert_eq!(weft::flow::layout::load(&dir)?["design"], [40, 60]);
        assert_eq!(talks_about(&app), "design");
        assert_eq!(app.talking_node().as_deref(), Some("design"));

        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert!(disk(&dir).node("plan").is_ok(), "{}", app.status);
        assert_eq!(app.canvas.selected_id(), Some("plan"));
        assert!(dir.join("nodes/plan.md").exists());
        assert!(!dir.join("nodes/design.md").exists());
        assert_eq!(weft::flow::layout::load(&dir)?["plan"], [40, 60]);
        assert_eq!(talks_about(&app), "plan");
        assert_eq!(app.talking_node().as_deref(), Some("plan"));

        // Held until the definition is complete, the conversation included.
        click(&mut ui, &mut app, "删除产出");
        assert!(app.session().context("会话")?.pending(), "{}", app.status);
        fill(&mut ui, &mut app, &ctx, Field::Id, "design");
        assert_eq!(app.canvas.selected_id(), Some("design"), "{}", app.status);
        assert_eq!(app.talking_node().as_deref(), Some("design"));
        assert_eq!(talks_about(&app), "plan");
        assert_eq!(app.canvas.positions()["design"], [40, 60]);
        assert!(disk(&dir).node("design").is_err());
        fill(&mut ui, &mut app, &ctx, Field::NewGive, "plan");
        assert!(!app.session().context("会话")?.pending(), "{}", app.status);
        assert!(disk(&dir).node("design").is_ok());
        assert_eq!(talks_about(&app), "design");
        assert_eq!(weft::flow::layout::load(&dir)?["design"], [40, 60]);
        drop(repo);
        Ok(())
    }

    #[test]
    fn the_form_alone_completes_a_shared_node_and_a_command() -> Result<()> {
        let (repo, dir, ctx, mut app, mut ui) = window()?;
        let roles = repo.path().join("roles/independent-review");
        std::fs::create_dir_all(&roles)?;
        for file in std::fs::read_dir("roles/independent-review")? {
            let file = file?;
            std::fs::copy(file.path(), roles.join(file.file_name()))?;
        }
        app.rescan()?;
        ui.settle(&mut app);
        app.perform(edit::Command::Add(
            edit::NewNode::Shared("independent-review@1.0.0".into()),
            None,
        ));
        let id = "independent-review";
        assert!(app.session().context("会话")?.pending(), "{}", app.status);
        app.layout.max = true;
        ui.size = vec2(1180., 4000.);
        ui.settle(&mut app);
        assert!(
            ui.shows("缺少必填知识绑定：guidelines"),
            "{:?}",
            ui.labels()
        );

        // The role decides these, so the form does not change them.
        click(&mut ui, &mut app, "交付代码改动（writes）");
        assert!(!app.session().context("会话")?.doc.node(id)?.writes);

        // Every source in the list at once, with no scrolling inside it.
        ctx.style_mut(|s| s.spacing.combo_height = 2000.);
        for (slot, source) in [
            ("requirement", "run.requirement"),
            ("criteria", "plan.plan"),
            ("diff", "implement.changes"),
            ("test_log", "check.log"),
        ] {
            let node = app.session().context("会话")?.doc.node(id)?.clone();
            if node.bind.contains_key(slot) {
                continue;
            }
            let heading = ui.find(|text, _| text.starts_with(&format!("输入 {slot} ·")));
            let choice = ui.find(|text, at| text == "未绑定" && at.y > heading.y);
            ui.click(&mut app, choice);
            let option = ui.find(|text, at| text == source && at.y > choice.y);
            ui.click(&mut app, option);
        }
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::Knowledge("guidelines".into()),
            "AGENTS.md",
        );
        let issues = app.session().context("会话")?.issues.clone();
        assert!(!app.session().context("会话")?.pending(), "{issues:?}");
        assert_eq!(disk(&dir).node(id)?.knowledge["guidelines"], "AGENTS.md");

        // A workflow with no command defined gets one from the node.
        let blank =
            Workflow::create_blank(repo.path(), "blank", "anthropic/claude-opus-5-5", "medium")?;
        app.layout.max = false;
        ui.size = vec2(1180., 760.);
        app.load_workflow(blank.clone(), None)?;
        ui.settle(&mut app);
        app.perform(edit::Command::Add(edit::NewNode::Kind(Kind::Command), None));
        app.layout.max = true;
        ui.size = vec2(1180., 4000.);
        ui.settle(&mut app);
        fill(&mut ui, &mut app, &ctx, Field::NewCommand, "hello");
        assert!(ui.shows("命令 hello 为空"), "{:?}", ui.labels());
        fill(
            &mut ui,
            &mut app,
            &ctx,
            Field::Command("hello".into()),
            "git\nstatus",
        );
        let issues = app.session().context("会话")?.issues.clone();
        assert!(!app.session().context("会话")?.pending(), "{issues:?}");
        assert_eq!(disk(&blank).node("command")?.run, ["hello"]);
        assert_eq!(disk(&blank).commands["hello"], ["git", "status"]);
        Ok(())
    }

    #[test]
    fn typed_text_is_saved_to_its_own_node_however_it_is_left() -> Result<()> {
        let (_repo, dir, ctx, mut app, mut ui) = window()?;
        let title = |id: &str| disk(&dir).node(id).unwrap().title.clone();
        let choose = |ui: &mut Probe, app: &mut App, id: &str| {
            app.layout.max = false;
            ui.size = vec2(1600., 900.);
            ui.settle(app);
            app.canvas.fit();
            ui.settle(app);
            let card = at(app, id);
            ui.click(app, card);
        };

        // Another node is clicked.
        choose(&mut ui, &mut app, "plan");
        write(&mut ui, &mut app, &ctx, Field::Title, "一");
        assert_eq!(title("plan"), "方案");
        let card = at(&app, "implement");
        ui.click(&mut app, card);
        assert_eq!(
            (title("plan"), title("implement")),
            ("一".into(), "实现".into())
        );

        // Another page.
        write(&mut ui, &mut app, &ctx, Field::Title, "二");
        click(&mut ui, &mut app, "Loop 过程");
        assert_eq!(title("implement"), "二", "{}", app.status);
        click(&mut ui, &mut app, "定义与产出");

        // Reading the workflow again, and going to another.
        write(&mut ui, &mut app, &ctx, Field::Title, "三");
        app.load_workflow(dir.clone(), None)?;
        assert_eq!(title("implement"), "三");
        choose(&mut ui, &mut app, "check");
        write(&mut ui, &mut app, &ctx, Field::Title, "四");
        app.settle_typing();
        assert_eq!(title("check"), "四");

        // A run is refused when what was typed leaves the definition unfinished.
        choose(&mut ui, &mut app, "commit");
        write(&mut ui, &mut app, &ctx, Field::Command("stage".into()), " ");
        let start = super::super::background::Action::Start(dir.clone(), "做".into());
        let refused = app.launch(start).err().context("没有拒绝")?;
        assert!(refused.to_string().contains("未保存"), "{refused:#}");
        assert!(app.job.is_none());
        app.discard_changes();

        // One commit is one step back.
        choose(&mut ui, &mut app, "plan");
        fill(&mut ui, &mut app, &ctx, Field::Title, "五");
        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(title("plan"), "一", "{}", app.status);

        // The window is closed.
        write(&mut ui, &mut app, &ctx, Field::Title, "六");
        ui.close(&mut app);
        assert_eq!(title("plan"), "六");
        Ok(())
    }

    #[test]
    fn the_form_leads_to_shared_nodes_and_away_from_them() -> Result<()> {
        let (repo, dir, _ctx, mut app, mut ui) = window()?;
        let roles = repo.path().join("roles/independent-review");
        std::fs::create_dir_all(&roles)?;
        for file in std::fs::read_dir("roles/independent-review")? {
            let file = file?;
            std::fs::copy(file.path(), roles.join(file.file_name()))?;
        }
        app.rescan()?;
        ui.settle(&mut app);
        let role = |id: &str| disk(&dir).node(id).unwrap().role.clone();

        open(&mut ui, &mut app, "review");
        click(&mut ui, &mut app, "转为本地副本自由编辑");
        assert_eq!(role("review"), None, "{}", app.status);
        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(role("review").as_deref(), Some("independent-review@1.0.0"));

        click(&mut ui, &mut app, "打开共享节点编辑");
        assert!(app.editors.role_draft.is_some(), "{}", app.status);
        app.editors.role_draft = None;
        app.layout.show(panel::PanelTab::Workflow);

        // A definition opens a newly chosen node on its form.
        app.page = panel::Detail::Process;
        open(&mut ui, &mut app, "plan");
        assert!(app.page == panel::Detail::Definition);
        click(&mut ui, &mut app, "提取为共享节点");
        click(&mut ui, &mut app, "提取到共享节点库");
        assert!(repo.path().join("roles/plan/role.json").exists(), "{}", app.status);
        assert!(app.editors.role_draft.is_some());
        Ok(())
    }

    fn move_to_layout(dir: &Path) -> Result<()> {
        weft::flow::layout::update(dir, &[("plan".into(), Some([40, 60]))].into())
    }
}
