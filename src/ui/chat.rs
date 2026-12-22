use super::*;
use anyhow::{Context, ensure};
use background::{Action, Job};
use egui::Ui;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use weft::{
    effort,
    flow::{self, Agent, Apply, Conversation, SavedMessage, Scope, Speaker},
};

/// What a conversation without a title is called.
const UNNAMED: &str = "新对话";

/// The conversation on show.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Current {
    /// Not stored until its first message.
    Draft(Scope),
    Saved(i64),
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) current: Option<Current>,
    scope: Option<Scope>,
    /// Empty until the conversation is stored and named.
    title: String,
    /// Every project's conversations, for the sidebar.
    pub(super) listed: Vec<Conversation>,
    /// The data version and time `listed` was read at.
    listed_at: Option<(u64, Instant)>,
    /// The conversation being renamed, what is typed, and whether the box has
    /// yet to take the keyboard.
    pub(super) renaming: Option<(i64, String, bool)>,
    /// The conversation a deletion is waiting to be confirmed for.
    pub(super) deleting: Option<(i64, String)>,
    /// Project groups folded away in the sidebar.
    pub(super) folded: HashSet<PathBuf>,
    messages: Vec<SavedMessage>,
    version: Option<u64>,
    composer: Option<composer::Composer>,
    drafts: Vec<(Current, String)>,
    model: String,
    effort: String,
    /// The model and level as this conversation opened, before any pick.
    shown: (String, String),
    /// Replies being written, by conversation: the job, what was asked and
    /// what to call the conversation if it fails.
    pending: HashMap<i64, (Job, String, String)>,
    /// The proposal for a new workflow last brought up on the canvas.
    offered: Option<i64>,
    /// A stored conversation has just been switched to and not yet read, so
    /// what it holds has not just arrived.
    opening: bool,
    confirm: Option<i64>,
    /// Why the conversation could not be read.
    pub(super) error: Option<String>,
}

impl Panel {
    pub fn poll(&mut self, ctx: &egui::Context) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        ctx.request_repaint_after(weft::view_control::POLL_INTERVAL);
        let done: Vec<_> = self
            .pending
            .iter_mut()
            .filter_map(|(&id, (job, _, _))| match job.finished() {
                Ok(false) => None,
                result => Some((id, result)),
            })
            .collect();
        let mut failed = Ok(());
        for (id, result) in done {
            let Some((_, text, name)) = self.pending.remove(&id) else {
                continue;
            };
            self.version = None;
            self.listed_at = None;
            if let Err(err) = result {
                if self.current == Some(Current::Saved(id))
                    && let Some(c) = &mut self.composer
                    && c.text().is_empty()
                {
                    c.draft(text);
                } else {
                    self.drafts.push((Current::Saved(id), text));
                }
                failed = Err(err.context(format!("对话「{name}」回复失败")));
            }
        }
        failed
    }

    /// What a stored conversation is called.
    pub(super) fn name_of(&self, id: i64, title: &str) -> String {
        match (title, self.pending.get(&id)) {
            ("", Some((_, _, name))) => name.clone(),
            ("", None) => UNNAMED.into(),
            _ => title.into(),
        }
    }

    pub(super) fn current_name(&self) -> String {
        match self.current {
            Some(Current::Saved(id)) => self.name_of(id, &self.title),
            _ => UNNAMED.into(),
        }
    }

    /// A reply is being written, here or by another process.
    pub(super) fn replying(&self, id: i64) -> bool {
        self.pending.contains_key(&id) || self.listed.iter().any(|c| c.id == id && c.busy)
    }

    fn select(&mut self, current: Current, scope: Scope, choice: (String, String)) {
        if let (Some(previous), Some(c)) = (self.current.take(), self.composer.take())
            && !c.text().is_empty()
        {
            self.drafts.push((previous, c.text()));
        }
        let mut composer = composer::Composer::new("");
        if let Some(i) = self.drafts.iter().position(|(key, _)| key == &current) {
            composer.draft(self.drafts.remove(i).1);
        }
        self.composer = Some(composer);
        self.opening = matches!(current, Current::Saved(_));
        self.current = Some(current);
        self.scope = Some(scope);
        self.title.clear();
        self.version = None;
        self.offered = None;
        self.confirm = None;
        self.error = None;
        self.messages.clear();
        (self.model, self.effort) = choice.clone();
        self.shown = choice;
    }
}

impl App {
    /// The agent a node conversation answers for, if its node still has one.
    fn scope_agent(&self, scope: &Scope) -> Option<Agent> {
        let Scope::Node {
            workflow,
            run_id,
            node_id,
            ..
        } = scope
        else {
            return None;
        };
        let definition = match run_id {
            Some(id) => self.db.as_ref()?.workflow(*id).ok()?,
            None => flow::Workflow::load(workflow).ok()?,
        };
        let node = definition.node(node_id).ok()?;
        if node.kind != flow::Kind::Agent {
            return None;
        }
        definition.agent(node).ok().cloned()
    }

    pub(super) fn open_chat(&mut self, current: Current) -> Result<()> {
        let (scope, saved) = match &current {
            Current::Draft(scope) => (scope.clone(), Default::default()),
            Current::Saved(id) => {
                let c = self
                    .db
                    .as_ref()
                    .context("运行库不可用")?
                    .conversation(*id)?;
                (c.scope, (c.model, c.effort))
            }
        };
        let agent = self.scope_agent(&scope);
        let choice = flow::chat_choice(agent.as_ref(), (&saved.0, &saved.1), None, None);
        self.chat.select(current, scope, choice);
        self.sync_chat()
    }

    /// A conversation about a new workflow, not yet stored.
    pub(super) fn new_chat(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let result = self.open_chat(Current::Draft(Scope::Architect { project }));
        self.report(result);
    }

    /// Where an opened project picks up: its conversation last used.
    pub(super) fn open_latest_chat(&mut self) {
        let latest = self
            .db
            .as_ref()
            .zip(self.project.as_deref())
            .and_then(|(db, project)| db.conversations(Some(project)).ok())
            .and_then(|all| all.first().map(|c| c.id));
        match latest {
            Some(id) => {
                let result = self.open_chat(Current::Saved(id));
                self.report(result);
            }
            None => self.new_chat(),
        }
    }

    /// The conversation about the chosen node, the latest one if there are any.
    pub(super) fn open_node_chat(&mut self, node_id: String) -> Result<()> {
        let scope = Scope::Node {
            project: self.project.clone().context("请先选择工程")?,
            workflow: self.work.dir.clone().context("请先打开工作流")?,
            run_id: self.work.run_id,
            node_id,
        };
        let db = self.db.as_ref().context("运行库不可用")?;
        let current = match db.latest_conversation(&scope)? {
            Some(id) => Current::Saved(id),
            None => Current::Draft(scope),
        };
        self.layout.max = false;
        self.open_chat(current)
    }

    /// Shows a conversation from the sidebar, opening its project first.
    pub(super) fn switch_chat(&mut self, project: &Path, id: i64) -> Result<()> {
        self.layout.max = false;
        if self.project.as_deref() == Some(project) {
            self.open_chat(Current::Saved(id))
        } else {
            self.open_at(project, Some(id))
        }
    }

    pub(super) fn rename_chat(&mut self, id: i64, title: &str) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        db.rename_conversation(id, title)?;
        if self.chat.current == Some(Current::Saved(id)) {
            self.chat.title = title.trim().into();
        }
        self.chat.listed_at = None;
        Ok(())
    }

    pub(super) fn delete_chat(&mut self, id: i64) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        db.delete_conversation(id)?;
        self.chat.listed_at = None;
        self.chat
            .drafts
            .retain(|(key, _)| *key != Current::Saved(id));
        if self.chat.current == Some(Current::Saved(id)) {
            self.leave_chat();
        }
        Ok(())
    }

    /// Moves off a conversation that no longer exists.
    fn leave_chat(&mut self) {
        self.chat.current = None;
        self.chat.composer = None;
        self.open_latest_chat();
    }

    /// Keeps the sidebar's list current: on every change, and by the clock for
    /// its ages and for replies other processes are writing.
    pub(super) fn refresh_chats(&mut self, ctx: &egui::Context) -> Result<()> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let version = self.work.version.unwrap_or_default();
        let wait = if self.chat.listed.iter().any(|c| c.busy) {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(30)
        };
        ctx.request_repaint_after(wait);
        if self
            .chat
            .listed_at
            .is_some_and(|(seen, at)| seen == version && at.elapsed() < wait)
        {
            return Ok(());
        }
        self.chat.listed_at = Some((version, Instant::now()));
        self.chat.listed = db.conversations(None)?;
        Ok(())
    }

    /// Reads what is new in the current conversation.
    pub(super) fn sync_chat(&mut self) -> Result<()> {
        let version = self.work.version.unwrap_or_default();
        if self.chat.version == Some(version) {
            return Ok(());
        }
        let Some(Current::Saved(id)) = self.chat.current else {
            return Ok(());
        };
        let db = self.db.as_ref().context("运行库不可用")?;
        // Deleted by another process.
        let Ok(conversation) = db.conversation(id) else {
            self.leave_chat();
            return Ok(());
        };
        self.chat.title = conversation.title;
        self.chat.messages = db.messages(id)?;
        self.chat.version = Some(version);

        let pending = |m: &&SavedMessage| {
            m.message
                .proposal_json
                .as_ref()
                .is_some_and(|p| p["kind"] == "propose_workflow" && p["status"] == "pending")
        };
        // A preview goes once its proposal has been decided, here or elsewhere.
        if let Some(shown) = self.work.preview
            && self
                .chat
                .messages
                .iter()
                .any(|m| m.id == shown && !pending(&m))
        {
            self.clear_canvas();
        }
        let latest = self.chat.messages.iter().rev().find(pending).map(|m| m.id);
        let opening = std::mem::take(&mut self.chat.opening);
        if latest != self.chat.offered {
            self.chat.offered = latest;
            if let Some(id) = latest {
                self.preview_proposal(id)?;
                // Only one that has just arrived opens a closed panel.
                if !opening {
                    self.layout.show(panel::PanelTab::Workflow);
                }
            }
        }
        Ok(())
    }

    /// Shows a proposed workflow on the canvas without saving it.
    fn preview_proposal(&mut self, id: i64) -> Result<()> {
        let proposal = self
            .chat
            .messages
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.message.proposal_json.as_ref())
            .context("找不到这个提案")?;
        let view = flow::preview(proposal)?;
        self.clear_canvas();
        self.canvas = Canvas::from_view(&view);
        self.work.view = Some(view);
        self.work.preview = Some(id);
        self.update_status();
        Ok(())
    }

    pub(super) fn chat_panel(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let well = ui.max_rect();
        ui.painter().rect(
            well,
            6,
            t.well,
            Stroke::new(1.0_f32, t.groove),
            egui::StrokeKind::Inside,
        );
        if let Some(error) = &self.chat.error {
            ui.colored_label(t.fail, error);
        }
        let (Some(scope), Some(current)) = (self.chat.scope.clone(), self.chat.current.clone())
        else {
            return;
        };
        let name = self.chat.current_name();
        let heading = match &scope {
            Scope::Node {
                node_id, run_id, ..
            } => format!(
                "{name}  ·  {node_id} · {}",
                run_id.map_or("工作流定义".into(), |r| format!("#{r}"))
            ),
            Scope::Architect { .. } => name,
        };
        let hint = if matches!(scope, Scope::Architect { .. }) {
            "描述目标、步骤和验收条件。提案确认后才会写入 workflows 目录。"
        } else {
            "可以追问节点的输入、结果或失败原因，也可以提出说明、模型、权限和连线的修改。"
        };
        let saved = match current {
            Current::Saved(id) => Some(id),
            Current::Draft(_) => None,
        };
        let mut action = None;
        let mut send = false;
        let can_replay = self.work.run_id.is_some() && self.job.is_none() && !self.work.busy();
        let previewing = self.work.preview;
        let idle = !saved.is_some_and(|id| self.chat.replying(id));
        let Some(editor) = self.chat.composer.as_mut() else {
            return;
        };
        let editor_id = saved.map_or("draft".into(), |id| id.to_string());
        // A readable column in a wide window.
        let column = (well.width() - 18.).min(DOCK_WIDTH);
        let inner = Rect::from_center_size(well.center(), vec2(column, well.height() - 16.));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            ui.set_width(column);
            ui.add(egui::Label::new(title(t, heading, 14.)).truncate());
            let history = (ui.available_height() - editor.height - 8.).max(70.);
            egui::ScrollArea::vertical()
                .id_salt(("chat_history", &editor_id))
                .max_height(history)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if self.chat.messages.is_empty() {
                        ui.weak(hint);
                    }
                    for m in &self.chat.messages {
                        ui.add_space(10.);
                        match m.message.role {
                            Speaker::User => user_block(ui, ("message", m.id), &m.message.content),
                            Speaker::Assistant => {
                                prose_block(ui, ("message", m.id), &m.message.content)
                            }
                        }
                        if let Some(p) = &m.message.proposal_json {
                            let response = ui.push_id(m.id, |ui| {
                                proposal_card(
                                    ui,
                                    m.id,
                                    p,
                                    previewing == Some(m.id),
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
                    // What was asked here shows until the reply's process has
                    // stored it.
                    if let Some((_, text, _)) = saved.and_then(|id| self.chat.pending.get(&id))
                        && !self.chat.messages.last().is_some_and(|m| {
                            m.message.role == Speaker::User && m.message.content == *text
                        })
                    {
                        ui.add_space(10.);
                        user_block(ui, "pending", text);
                    }
                    if !idle {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("正在回复…");
                        });
                    }
                });
            ui.spacing_mut().item_spacing.y = 4.;
            let dock = ui.push_id(("chat_editor", &editor_id), |ui| {
                ui.set_width(ui.available_width());
                let model = &mut self.chat.model;
                let level = &mut self.chat.effort;
                let lists = &mut self.model_lists;
                send = editor.chat(ui, !idle, &mut |ui| {
                    lists.inline_editor(ui, "auto", model, level);
                    !model.ends_with('/') && effort::levels("auto", model).contains(&level.as_str())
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
            let result = match action {
                Choice::Details(id, text) => {
                    self.detail = Some((format!("提案 #{id}"), text));
                    Ok(())
                }
                Choice::Preview(id) => {
                    self.layout.show(panel::PanelTab::Workflow);
                    self.preview_proposal(id)
                }
                Choice::Decide(id, mode) => self.handle_proposal(id, mode),
            };
            self.report(result);
        }
    }

    fn send_chat(&mut self, scope: Scope, text: String) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        let project = self.project.as_deref().context("请先打开工程")?;
        let id = match self.chat.current {
            Some(Current::Saved(id)) => id,
            _ => {
                let id = db.create_conversation(&scope, "", None, None)?.id;
                self.chat.current = Some(Current::Saved(id));
                id
            }
        };
        self.chat.listed_at = None;
        ensure!(!self.chat.pending.contains_key(&id), "正在回复");
        // Untouched selectors stay unsaved, so the conversation keeps
        // following its node.
        let picked = self.chat.shown.0 != self.chat.model || self.chat.shown.1 != self.chat.effort;
        let job = Job::launch(
            project,
            Action::Chat {
                conversation: id,
                model: picked.then(|| self.chat.model.clone()),
                effort: picked.then(|| self.chat.effort.clone()),
                text: text.clone(),
            },
        )?;
        let name = if self.chat.title.is_empty() {
            short(first_line(&text), 20)
        } else {
            self.chat.title.clone()
        };
        self.chat.pending.insert(id, (job, text, name));
        if let Some(composer) = &mut self.chat.composer {
            composer.clear();
        }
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
            self.layout.show(panel::PanelTab::Workflow);
            if let Some(id) = node {
                self.choose_node(&id, false)?;
                self.page = panel::Detail::Definition;
            }
            self.status = "工作流已保存 · 可从画布底部发起新运行".into();
        }
        Ok(())
    }
}

/// What the user said, set off from the replies.
fn user_block(ui: &mut Ui, id: impl std::hash::Hash, text: &str) {
    egui::Frame::new()
        .fill(theme(ui.ctx()).chip)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            prose_block(ui, id, text);
        });
}

enum Choice {
    Preview(i64),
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
            .then_some(Choice::Preview(id));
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
    fn architect_previews_without_writing_and_node_click_keeps_the_chat() -> Result<()> {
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
        let conversation = db.latest_or_create(&scope)?;
        let id = db.append_message(
            conversation,
            &flow::Message {
                role: Speaker::Assistant,
                content: "三步建图".into(),
                proposal_json: Some(draft.clone()),
            },
        )?;
        // An imported history entry can be inspected, but cannot grant apply authority.
        assert!(db.apply(root.path(), id, Apply::Workflow, &|_| {}).is_err());
        db.rename_conversation(conversation, "三步流程方案")?;
        app.open_latest_chat();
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
                for caption in ["三步流程方案", "确认并保存工作流", "发送"] {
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
        assert!(app.chat.current == Some(Current::Saved(conversation)));
        assert_eq!(app.chat.messages.len(), 1);
        app.open_node_chat("b".into())?;
        assert!(matches!(&app.chat.scope,Some(Scope::Node{node_id,..}) if node_id=="b"));
        assert!(app.chat.messages.is_empty());
        assert!(app.composer.is_some());
        Ok(())
    }
}
