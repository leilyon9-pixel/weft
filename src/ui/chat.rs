use super::*;
use anyhow::{Context, ensure};
use background::{Action, Job};
use egui::Ui;
use weft::{
    effort,
    flow::{self, Apply, SavedMessage, Scope, Speaker},
};

#[derive(Default)]
pub(super) struct Panel {
    scope: Option<Scope>,
    messages: Vec<SavedMessage>,
    version: Option<u64>,
    composer: Option<composer::Composer>,
    drafts: Vec<(Scope, String)>,
    model: String,
    effort: String,
    /// The model and level as this conversation opened, before any pick.
    shown: (String, String),
    pending: Option<(Job, Scope, String)>,
    preview: Option<i64>,
    confirm: Option<i64>,
}

impl Panel {
    pub fn poll(&mut self, ctx: &egui::Context) -> Result<()> {
        if let Some((job, _, _)) = &mut self.pending {
            ctx.request_repaint_after(weft::view_control::POLL_INTERVAL);
            let result = job.finished();
            if matches!(result, Ok(false)) {
                return Ok(());
            }
            let (_, scope, text) = self.pending.take().unwrap();
            self.version = None;
            if let Err(err) = result {
                if self.scope.as_ref() == Some(&scope)
                    && let Some(c) = &mut self.composer
                    && c.text().is_empty()
                {
                    c.draft(text);
                } else {
                    self.drafts.push((scope, text));
                }
                return Err(err);
            }
        }
        Ok(())
    }

    fn select(&mut self, scope: Scope, choice: (String, String)) {
        if let (Some(previous), Some(c)) = (self.scope.take(), self.composer.take())
            && !c.text().is_empty()
        {
            self.drafts.push((previous, c.text()));
        }
        let mut composer = composer::Composer::new("");
        if let Some(i) = self.drafts.iter().position(|(key, _)| key == &scope) {
            composer.draft(self.drafts.remove(i).1);
        }
        self.composer = Some(composer);
        self.scope = Some(scope);
        self.version = None;
        self.confirm = None;
        self.messages.clear();
        (self.model, self.effort) = choice.clone();
        self.shown = choice;
    }
}

impl App {
    pub(super) fn begin_architect(&mut self) {
        self.work.run_id = None;
        self.work.dir = None;
        self.work.view = None;
        self.work.steps.clear();
        self.work.inspect = Default::default();
        self.work.starting = None;
        self.work.follow = false;
        self.canvas = Canvas::default();
        self.composer = None;
        self.tab = Tab::Chat;
        self.show_right = true;
        self.chat.preview = None;
        self.chat.version = None;
        self.status = "对话建图 · 确认后保存到工程".into();
    }

    fn sync_chat(&mut self) -> Result<()> {
        let project = self.project.clone().context("请先选择工程")?;
        let mut agent = None;
        let scope = if let (Some(dir), Some(id)) = (&self.work.dir, self.canvas.selected_id()) {
            if let Some(view) = &self.work.view
                && let Ok(node) = view.workflow.node(id)
                && node.kind == flow::Kind::Agent
            {
                agent = view.workflow.agent(node).ok().cloned();
            }
            Scope::Node {
                project,
                workflow: dir.clone(),
                node_id: id.into(),
                run_id: self.work.run_id,
            }
        } else {
            Scope::Architect { project }
        };
        let db = self.db.as_ref().context("运行库不可用")?;
        if self.chat.scope.as_ref() != Some(&scope) {
            let saved = db
                .latest_conversation(&scope)?
                .map(|id| db.conversation(id))
                .transpose()?;
            let saved = saved
                .as_ref()
                .map_or(("", ""), |c| (c.model.as_str(), c.effort.as_str()));
            let choice = flow::chat_choice(agent.as_ref(), saved, None, None);
            self.chat.select(scope.clone(), choice);
        }
        let version = self.work.version.unwrap_or_default();
        if self.chat.version != Some(version) {
            self.chat.messages = match db.latest_conversation(&scope)? {
                Some(id) => db.messages(id)?,
                None => Vec::new(),
            };
            self.chat.version = Some(version);
        }
        if self.work.dir.is_none() {
            let pending = self.chat.messages.iter().rev().find(|m| {
                m.message
                    .proposal_json
                    .as_ref()
                    .is_some_and(|p| p["kind"] == "propose_workflow" && p["status"] == "pending")
            });
            let id = pending.map(|m| m.id);
            if self.chat.preview != id || id.is_some() && self.work.view.is_none() {
                if let Some(m) = pending {
                    let view = flow::preview(m.message.proposal_json.as_ref().unwrap())?;
                    self.canvas = Canvas::from_view(&view);
                    self.status = format!(
                        "预览 · {} · {} 个节点 · 尚未保存",
                        view.workflow.name,
                        view.workflow.nodes.len()
                    );
                    self.work.view = Some(view);
                } else {
                    self.work.view = None;
                    self.canvas = Canvas::default();
                    self.status = "对话建图 · 确认后保存到工程".into();
                }
                self.chat.preview = id;
            }
        }
        Ok(())
    }

    pub(super) fn chat_panel(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        if let Err(e) = self.sync_chat() {
            ui.colored_label(t.fail, format!("{e:#}"));
            return;
        }
        let scope = self.chat.scope.clone().unwrap();
        let architect = matches!(scope, Scope::Architect { .. });
        let heading = match &scope {
            Scope::Node {
                node_id, run_id, ..
            } => format!(
                "{} · {}",
                node_id,
                run_id.map_or("工作流定义".into(), |r| format!("#{r}"))
            ),
            Scope::Architect { .. } => "对话建图".into(),
        };
        let mut action = None;
        let mut send = false;
        let hint = if architect {
            "描述目标、步骤和验收条件。提案确认后才会写入 workflows 目录。"
        } else {
            "可以追问节点的输入、结果或失败原因，也可以提出说明、模型、权限和连线的修改。"
        };
        let can_replay = self.work.run_id.is_some() && self.job.is_none() && !self.work.busy();
        let previewing = self.work.dir.is_none();
        let editor = self.chat.composer.as_mut().unwrap();
        let scope_id = serde_json::to_string(&scope).unwrap_or_default();
        let idle = self.chat.pending.is_none();
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(9, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(title(t, heading, 14.));
                if previewing && let Some(id) = self.canvas.selected_id() {
                    ui.weak(format!("预览节点 · {id}"));
                }
                let history = (ui.available_height() - editor.height - 8.).max(70.);
                egui::ScrollArea::vertical()
                    .id_salt(("chat_history", &scope_id))
                    .max_height(history)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.chat.messages.is_empty() {
                            ui.weak(hint);
                        }
                        for m in &self.chat.messages {
                            ui.add_space(6.);
                            let name = match m.message.role {
                                Speaker::User => "你",
                                Speaker::Assistant => "助手",
                            };
                            ui.label(title(t, name, 12.));
                            prose_block(ui, ("message", m.id), &m.message.content);
                            if let Some(p) = &m.message.proposal_json {
                                let response = ui.push_id(m.id, |ui| {
                                    proposal_card(
                                        ui,
                                        m.id,
                                        p,
                                        previewing,
                                        can_replay,
                                        idle,
                                        &mut self.chat.confirm,
                                    )
                                });
                                if response.inner.is_some() {
                                    action = response.inner;
                                }
                            }
                        }
                        if let Some((_, current, text)) = &self.chat.pending
                            && current == &scope
                        {
                            ui.label(title(t, "你", 12.));
                            prose_block(ui, "pending", text);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.weak("正在回复…");
                            });
                        }
                    });
                ui.spacing_mut().item_spacing.y = 4.;
                let dock = ui.push_id(("chat_editor", &scope_id), |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().combo_width = ui.available_width();
                    self.model_lists.editor(
                        ui,
                        "auto",
                        &mut self.chat.model,
                        &mut self.chat.effort,
                    );
                    let ready = !self.chat.model.ends_with('/')
                        && effort::levels("auto", &self.chat.model)
                            .contains(&self.chat.effort.as_str());
                    egui::ScrollArea::vertical()
                        .id_salt("chat_editor")
                        .max_height(136.)
                        .show(ui, |ui| {
                            send = editor.chat(ui, !idle || !ready);
                        });
                });
                let height = dock.response.rect.height();
                if (editor.height - height).abs() > 1. {
                    editor.height = height;
                    ui.ctx().request_repaint();
                }
            });
        if send {
            let message = editor.text();
            let result = self.send_chat(scope, message);
            self.report(result);
        } else if let Some(action) = action {
            match action {
                Choice::Details(id, text) => self.detail = Some((format!("提案 #{id}"), text)),
                Choice::Preview => self.begin_architect(),
                Choice::Decide(id, mode) => {
                    let result = self.handle_proposal(id, mode);
                    self.report(result);
                }
            }
        }
    }

    fn send_chat(&mut self, scope: Scope, text: String) -> Result<()> {
        ensure!(self.chat.pending.is_none(), "正在回复");
        if matches!(scope, Scope::Architect { .. }) && self.work.dir.is_some() {
            self.begin_architect();
        }
        let db = self.db.as_ref().context("运行库不可用")?;
        let conversation = db.latest_or_create(&scope)?;
        // Untouched selectors stay unsaved, so the conversation keeps
        // following its node.
        let picked = self.chat.shown.0 != self.chat.model || self.chat.shown.1 != self.chat.effort;
        let job = Job::launch(
            self.project.as_deref().context("请先打开工程")?,
            Action::Chat {
                conversation,
                model: picked.then(|| self.chat.model.clone()),
                effort: picked.then(|| self.chat.effort.clone()),
                text: text.clone(),
            },
        )?;
        self.chat.pending = Some((job, scope, text));
        self.chat.composer.as_mut().unwrap().clear();
        self.last_error = None;
        Ok(())
    }

    fn handle_proposal(&mut self, id: i64, mode: Apply) -> Result<()> {
        self.chat.confirm = None;
        if matches!(mode, Apply::Rerun) {
            return self.launch(Action::ApplyRerun(id));
        }
        let project = self.project.as_deref().context("请选择工程")?;
        let applied =
            self.db
                .as_ref()
                .context("运行库不可用")?
                .apply(project, id, mode, &|_| {})?;
        self.chat.version = None;
        if let Some(path) = applied.workflow {
            let node = match &self.chat.scope {
                Some(Scope::Node { node_id, .. }) => Some(node_id.clone()),
                _ => None,
            };
            self.work.definitions = flow::discover(project)?;
            let path = self
                .work
                .definitions
                .iter()
                .find(|d| d.path.canonicalize().ok() == path.canonicalize().ok())
                .map_or(path, |w| w.path.clone());
            self.load_workflow(path, None)?;
            if let Some(id) = node {
                self.choose_node(&id, false)?;
                self.tab = Tab::Definition;
            }
            self.status = "工作流已保存 · 可从画布底部发起新运行".into();
        }
        Ok(())
    }
}

enum Choice {
    Preview,
    Details(i64, String),
    Decide(i64, Apply),
}

fn proposal_card(
    ui: &mut Ui,
    id: i64,
    p: &serde_json::Value,
    previewing: bool,
    can_replay: bool,
    idle: bool,
    confirm: &mut Option<i64>,
) -> Option<Choice> {
    let architect = p["kind"] == "propose_workflow";
    if let Some(nodes) = p["downstream"].as_array() {
        let names = nodes
            .iter()
            .filter_map(|n| n.as_str())
            .collect::<Vec<_>>()
            .join("、");
        ui.weak(if names.is_empty() {
            "无下游节点".into()
        } else {
            format!("影响下游 · {names}")
        });
    }
    if let Some(diff) = p["diff"].as_str() {
        if !architect {
            code_block(ui, ("proposal", id), diff);
        } else if let Some(name) = p["change"]["workflow"]["name"].as_str() {
            ui.label(format!("workflows/{name}/"));
            if p["change"]["workflow"]["commands"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
                || p["change"]["workflow"]["requires"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
            {
                ui.weak("含本地命令，运行前请检查完整定义。");
            }
        }
        if tag(
            ui,
            None,
            if architect {
                "查看完整定义及命令"
            } else {
                "查看完整 diff"
            },
        )
        .clicked()
        {
            return Some(Choice::Details(id, diff.into()));
        }
    }
    if p["status"] != "pending" {
        ui.weak(match p["status"].as_str() {
            Some("applied") => "已写入工作流",
            Some("rerun") => "已用于本次运行",
            Some("ignored") => "已忽略",
            _ => "历史提案",
        });
        return None;
    }
    if architect && !previewing {
        return button(ui, "在画布中预览", ButtonKind::Secondary)
            .clicked()
            .then_some(Choice::Preview);
    }
    ui.add_enabled_ui(idle, |ui| {
        let caption = if architect {
            "确认并保存工作流"
        } else {
            "应用到工作流"
        };
        if button(ui, caption, ButtonKind::Primary).clicked() {
            return Some(Choice::Decide(id, Apply::Workflow));
        }
        if !architect && can_replay && p["step"].is_i64() {
            if *confirm == Some(id) {
                ui.weak("将恢复运行副本并重做后续步骤，源工作流不变。");
                let replay = ui
                    .horizontal_wrapped(|ui| {
                        let yes = button(ui, "确认重跑", ButtonKind::Primary).clicked();
                        if button(ui, "取消", ButtonKind::Ghost).clicked() {
                            *confirm = None;
                        }
                        yes
                    })
                    .inner;
                if replay {
                    return Some(Choice::Decide(id, Apply::Rerun));
                }
            } else if button(ui, "仅应用到本次并重跑本节点", ButtonKind::Secondary).clicked()
            {
                *confirm = Some(id);
            }
        }
        button(ui, "忽略", ButtonKind::Ghost)
            .clicked()
            .then_some(Choice::Decide(id, Apply::Ignore))
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;
    use serde_json::json;
    #[test]
    fn architect_previews_without_writing_and_node_click_opens_chat() -> Result<()> {
        let root = tempfile::tempdir()?;
        sys::git(root.path(), &["init"])?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let mut frame = eframe::Frame::_new_kittest();
        let scope = Scope::Architect {
            project: app.project.clone().unwrap(),
        };
        let draft = json!({"kind":"propose_workflow","status":"pending","diff":"workflow.json",
            "change":{"workflow":{"name":"测试流程","format":1,"nodes":[
                {"id":"a","title":"需求","kind":"human","reads":["run.requirement"]},
                {"id":"b","title":"核对","kind":"human","reads":["a.comment"]},
                {"id":"c","title":"交付","kind":"human","reads":["b.comment"]}
            ]},"bodies":{"a":"确认需求","b":"核对需求","c":"交付结果"}}});
        let db = app.db.as_ref().unwrap();
        let id = db.append_message(
            db.latest_or_create(&scope)?,
            &flow::Message {
                role: Speaker::Assistant,
                content: "三步建图".into(),
                proposal_json: Some(draft.clone()),
            },
        )?;
        // An imported history entry can be inspected, but cannot grant apply authority.
        assert!(db.apply(root.path(), id, Apply::Workflow, &|_| {}).is_err());
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                let mut labels = Vec::new();
                for _ in 0..4 {
                    let out = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                            ..Default::default()
                        },
                        |ctx| app.update(ctx, &mut frame),
                    );
                    labels = out
                        .shapes
                        .into_iter()
                        .filter_map(|item| {
                            if let egui::Shape::Text(t) = item.shape
                                && item.clip_rect.intersects(t.visual_bounding_rect())
                                && t.pos.y < size.y - STATUS_HEIGHT
                            {
                                Some(t.galley.text().to_owned())
                            } else {
                                None
                            }
                        })
                        .collect();
                }
                for caption in ["对话建图", "确认并保存工作流", "发送"] {
                    assert!(
                        labels.iter().any(|l| l.contains(caption)),
                        "缺少 {caption} {labels:?}"
                    );
                }
                assert_eq!(app.canvas.view_state().nodes, ["a", "b", "c"]);
                assert!(app.composer.is_none());
                assert!(!root.path().join("workflows").exists());
            }
        }
        let path = flow::preview(&draft)?
            .into_workflow()?
            .save_in_project(root.path())?;
        app.load_workflow(path, None)?;
        app.choose_node("b", false)?;
        app.sync_chat()?;
        assert!(app.tab == Tab::Chat);
        assert!(matches!(&app.chat.scope,Some(Scope::Node{node_id,..}) if node_id=="b"));
        assert!(app.chat.messages.is_empty());
        assert!(app.composer.is_some());
        Ok(())
    }
}
