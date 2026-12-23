use super::*;
use anyhow::{Context, ensure};
use background::{Action, Job};
use composer::Ask;
use egui::Ui;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use weft::{
    auth::Provider,
    effort,
    flow::{self, Activity, Agent, Apply, Conversation, NodeSubject, SavedMessage, Scope, Speaker},
};

/// What a conversation without a title is called.
const UNNAMED: &str = "新对话";

struct Pending {
    job: Job,
    /// What was asked, to put back if the reply fails.
    text: String,
    /// What to call the conversation until it has a title.
    name: String,
    /// The user asked for it to stop.
    stopping: bool,
}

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
    /// The node the conversation is about, if it is about one.
    subject: Option<NodeSubject>,
    /// The conversation to go back to from a node conversation, and its scope.
    back: Option<(Current, Scope)>,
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
    pub(super) composer: Option<composer::Composer>,
    drafts: Vec<(Current, String)>,
    model: String,
    effort: String,
    /// The model and level as this conversation opened, before any pick.
    shown: (String, String),
    /// Replies being written here, by conversation.
    pending: HashMap<i64, Pending>,
    /// Why the last question got no reply, by conversation.
    failed: HashMap<i64, String>,
    /// The proposal last brought up on the canvas.
    offered: Option<i64>,
    /// The workflow and run a preview stands in for, to go back to.
    origin: Option<(PathBuf, Option<i64>)>,
    /// A stored conversation has just been switched to and not yet read, so
    /// what it holds has not just arrived.
    opening: bool,
    confirm: Option<i64>,
    /// Why the conversation could not be read.
    pub(super) error: Option<String>,
}

impl Panel {
    /// A failed reply is told in its conversation, and returned as an error
    /// too unless that conversation is on show and `visible`.
    pub fn poll(
        &mut self,
        ctx: &egui::Context,
        db: Option<&flow::Flow>,
        visible: bool,
    ) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        ctx.request_repaint_after(weft::view_control::POLL_INTERVAL);
        // Asked again until the process writing has taken the conversation.
        for (&id, _) in self.pending.iter().filter(|(_, p)| p.stopping) {
            if let Some(db) = db {
                db.request_stop(id)?;
            }
        }
        let done: Vec<_> = self
            .pending
            .iter_mut()
            .filter_map(|(&id, Pending { job, .. })| match job.finished() {
                Ok(false) => None,
                result => Some((id, result)),
            })
            .collect();
        let mut failed = Ok(());
        for (id, result) in done {
            let Some(Pending { text, name, .. }) = self.pending.remove(&id) else {
                continue;
            };
            self.version = None;
            self.listed_at = None;
            if let Err(err) = result {
                self.failed.insert(id, format!("{err:#}"));
                let on_show = self.current == Some(Current::Saved(id));
                if on_show
                    && let Some(c) = &mut self.composer
                    && c.text().is_empty()
                {
                    c.draft(text);
                } else {
                    self.drafts.push((Current::Saved(id), text));
                }
                if !(on_show && visible) {
                    failed = Err(err.context(format!("对话「{name}」回复失败")));
                }
            }
        }
        failed
    }

    /// Drops the failures that a sign-in has since put right.
    pub(super) fn signed_in(&mut self, connections: &title_bar::Connections) {
        self.failed.retain(|_, error| {
            !Provider::to_sign_in(error).is_some_and(|provider| connections.ready(provider))
        });
    }

    /// What a stored conversation is called.
    pub(super) fn name_of(&self, id: i64, title: &str) -> String {
        match (title, self.pending.get(&id)) {
            ("", Some(pending)) => pending.name.clone(),
            ("", None) => UNNAMED.into(),
            _ => title.into(),
        }
    }

    pub(super) fn current_name(&self) -> String {
        match (&self.current, &self.subject) {
            (Some(Current::Saved(id)), _) => self.name_of(*id, &self.title),
            (_, Some(subject)) => subject.title.clone(),
            _ => UNNAMED.into(),
        }
    }

    /// A reply is being written, here or by another process.
    pub(super) fn replying(&self, id: i64) -> bool {
        self.pending.contains_key(&id) || self.listed.iter().any(|c| c.id == id && c.busy)
    }

    /// Keeps the conversation on show on a node of `dir` whose ID changed.
    pub(super) fn follow_rename(&mut self, dir: &Path, old: &str, new: &str) {
        let absolute = |path: &Path| std::path::absolute(path).ok();
        let follow = |scope: &mut Scope| {
            if let Scope::Node {
                workflow,
                run_id: None,
                node_id,
                ..
            } = scope
                && node_id == old
                && absolute(workflow) == absolute(dir)
            {
                *node_id = new.into();
            }
        };
        let drafts = self.drafts.iter_mut().map(|(current, _)| current);
        for current in self.current.iter_mut().chain(drafts) {
            if let Current::Draft(scope) = current {
                follow(scope);
            }
        }
        self.scope.iter_mut().for_each(follow);
    }

    fn select(&mut self, current: Current, scope: Scope, choice: (String, String)) {
        let previous = self.current.take();
        if let (Some(previous), Some(c)) = (&previous, self.composer.take())
            && !c.text().is_empty()
        {
            self.drafts.push((previous.clone(), c.text()));
        }
        if matches!(scope, Scope::Node { .. })
            && let (Some(previous), Some(from @ Scope::Architect { .. })) =
                (previous, self.scope.take())
        {
            self.back = Some((previous, from));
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
        // A preview belongs to the conversation that offered it.
        let put_back = self.end_preview();
        self.report(put_back);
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
        self.refresh_subject();
        self.sync_chat()
    }

    /// Takes up the node's names again, which a changed definition may alter.
    pub(super) fn refresh_subject(&mut self) {
        self.chat.subject = self
            .db
            .as_ref()
            .zip(self.chat.scope.as_ref())
            .and_then(|(db, scope)| db.subject(scope));
        self.chat.version = None;
        self.chat.listed_at = None;
    }

    /// Whether the canvas has this definition or run on it.
    fn shows_workflow(&self, workflow: &Path, run_id: Option<i64>) -> bool {
        let absolute = |path: &Path| std::path::absolute(path).ok();
        self.work.preview.is_none()
            && self.work.run_id == run_id
            && self
                .work
                .dir
                .as_deref()
                .is_some_and(|dir| absolute(dir) == absolute(workflow))
    }

    /// What the canvas calls a node, which may be renamed and not yet saved.
    fn on_canvas(&self, node_id: &str, run_id: Option<i64>) -> String {
        self.session()
            .filter(|_| run_id.is_none())
            .map_or_else(|| node_id.into(), |s| s.shown_id(node_id))
    }

    /// The node on the canvas that the conversation is about.
    pub(super) fn talking_node(&self) -> Option<String> {
        match &self.chat.scope {
            Some(Scope::Node {
                project,
                workflow,
                run_id,
                node_id,
            }) if self.project.as_deref() == Some(project.as_path())
                && self.shows_workflow(workflow, *run_id) =>
            {
                Some(self.on_canvas(node_id, *run_id))
            }
            _ => None,
        }
    }

    /// Chooses the node under discussion on the canvas and brings it into view.
    fn locate_subject(&mut self) -> Result<()> {
        let Some(Scope::Node {
            workflow,
            run_id,
            node_id,
            ..
        }) = self.chat.scope.clone()
        else {
            return Ok(());
        };
        self.layout.show();
        if !self.shows_workflow(&workflow, run_id) {
            match run_id {
                Some(id) => self.show_run(id)?,
                None => self.load_workflow(workflow, None)?,
            }
        }
        let shown = self.on_canvas(&node_id, run_id);
        self.choose_node(&shown, true)
    }

    /// Returns to the conversation a node conversation was opened from, or
    /// else the project's latest one about no node.
    fn leave_node_chat(&mut self) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        let project = self.project.clone().context("请先打开工程")?;
        let back = self.chat.back.take().filter(|(current, scope)| {
            std::path::absolute(&project).is_ok_and(|p| scope.project() == &p)
                && match current {
                    Current::Saved(id) => db.conversation(*id).is_ok(),
                    Current::Draft(_) => true,
                }
        });
        let current = match back {
            Some((current, _)) => current,
            None => db
                .conversations(Some(&project))?
                .into_iter()
                .find(|c| matches!(c.scope, Scope::Architect { .. }))
                .map_or(Current::Draft(Scope::Architect { project }), |c| {
                    Current::Saved(c.id)
                }),
        };
        self.open_chat(current)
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
        anyhow::ensure!(
            self.work.run_id.is_some() || self.session().is_none_or(|s| s.on_disk(&node_id)),
            "节点 {node_id} 尚未保存，保存后可用"
        );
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
        self.open_chat(current)?;
        if let Some(composer) = &mut self.chat.composer {
            composer.focus();
        }
        Ok(())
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

    /// The workflow the canvas is on, or the one its preview stands in for.
    fn open_workflow(&self) -> Option<PathBuf> {
        match self.work.preview {
            Some(_) => self.chat.origin.as_ref().map(|(dir, _)| dir.clone()),
            None => self.work.dir.clone(),
        }
    }

    /// Takes a preview off the canvas and puts back what was there.
    fn end_preview(&mut self) -> Result<()> {
        if self.work.preview.is_none() {
            return Ok(());
        }
        self.clear_canvas();
        match self.chat.origin.take() {
            Some((dir, run)) => self.load_workflow(dir, run),
            None => Ok(()),
        }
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
            self.end_preview()?;
        }
        let latest = self.chat.messages.iter().rev().find(pending).map(|m| m.id);
        let opening = std::mem::take(&mut self.chat.opening);
        if latest != self.chat.offered {
            self.chat.offered = latest;
            if let Some(id) = latest {
                self.preview_proposal(id)?;
                // Only one that has just arrived opens a closed panel.
                if !opening {
                    self.layout.show();
                }
            }
        }
        Ok(())
    }

    /// Shows a proposed workflow on the canvas without saving it, its nodes
    /// where the ones they replace stand.
    fn preview_proposal(&mut self, id: i64) -> Result<()> {
        let proposal = self
            .chat
            .messages
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.message.proposal_json.as_ref())
            .context("找不到这个提案")?;
        let mut view = flow::preview(proposal)?;
        let target = proposal["target"].as_str().map(PathBuf::from);
        if let Some(target) = &target {
            let mut positions = flow::layout::load(target).unwrap_or_default();
            for (old, new) in proposal["renames"].as_object().into_iter().flatten() {
                if let (Some(new), Some(at)) = (new.as_str(), positions.remove(old)) {
                    positions.insert(new.into(), at);
                }
            }
            view.layout = positions;
        }
        let origin = match self.work.preview {
            Some(_) => self.chat.origin.take(),
            None => self.work.dir.clone().map(|dir| (dir, self.work.run_id)),
        };
        self.chat.origin = origin.or(target.map(|dir| (dir, None)));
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
        let heading = self.chat.current_name();
        let subject = self.chat.subject.clone();
        let detail = match (&scope, &subject) {
            (
                Scope::Node {
                    node_id, run_id, ..
                },
                Some(subject),
            ) => Some(format!(
                "节点对话 · {} · {node_id} · {}",
                subject.workflow,
                run_id.map_or("工作流定义".into(), |r| format!("#{r}"))
            )),
            _ => None,
        };
        let (hint, examples): (_, &[&str]) = match scope {
            Scope::Node { .. } => (
                "关于这一步，直接问，或者直接说要怎么改。",
                &["这一步为什么没通过？", "换一个更强的模型", "不通过最多打回 3 次"],
            ),
            Scope::Architect { .. } if self.open_workflow().is_some() => (
                "想怎么改这条工作流，直接说；也可以让我新建一条。",
                &["验收不过最多打回 3 次", "在最后加一步人工确认", "帮我做一个写周报的流程"],
            ),
            Scope::Architect { .. } => (
                "说说你想让哪件事自动完成，我来搭工作流。",
                &["帮我做一个写周报的流程", "修 bug：先定位，确认后再改，改完跑测试"],
            ),
        };
        let saved = match current {
            Current::Saved(id) => Some(id),
            Current::Draft(_) => None,
        };
        let mut action = None;
        let mut ask = None;
        let (mut locate, mut leave) = (false, false);
        let shown_run = match self.work.preview {
            Some(_) => self.chat.origin.as_ref().and_then(|(_, run)| *run),
            None => self.work.run_id,
        };
        let can_replay = shown_run.is_some()
            && matches!(&scope, Scope::Node { run_id: Some(run), .. } if self.run_idle(*run));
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
            if let Some(detail) = detail {
                ui.add(egui::Label::new(RichText::new(detail).size(12.).color(t.fg2)).truncate());
            }
            let history = (ui.available_height() - editor.height - 8.).max(70.);
            egui::ScrollArea::vertical()
                .id_salt(("chat_history", &editor_id))
                .max_height(history)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let failed = saved.and_then(|id| self.chat.failed.get(&id));
                    if self.chat.messages.is_empty() && failed.is_none() {
                        ui.weak(hint);
                        ui.add_space(8.);
                        for example in examples {
                            if button(ui, example, ButtonKind::Secondary).clicked() {
                                editor.draft((*example).into());
                                editor.focus();
                            }
                        }
                    }
                    for (i, m) in self.chat.messages.iter().enumerate() {
                        ui.add_space(10.);
                        match m.message.role {
                            Speaker::User => {
                                user_block(ui, &m.message.content);
                                let next = self.chat.messages.get(i + 1);
                                turn(
                                    ui,
                                    m,
                                    next.is_some_and(|n| n.message.role == Speaker::Assistant),
                                    next.is_none() && !idle,
                                );
                            }
                            Speaker::Assistant => {
                                prose_block(ui, ("message", m.id), &m.message.content)
                            }
                        }
                        if let Some(p) = &m.message.proposal_json {
                            let response = ui.push_id(m.id, |ui| {
                                proposal_card(ui, m.id, p, can_replay, idle, &mut self.chat.confirm)
                            });
                            if response.inner.is_some() {
                                action = response.inner;
                            }
                        }
                    }
                    // What was asked here shows until the reply's process has
                    // stored it.
                    if let Some(Pending { text, .. }) = saved.and_then(|id| self.chat.pending.get(&id))
                        && !self.chat.messages.last().is_some_and(|m| {
                            m.message.role == Speaker::User && m.message.content == *text
                        })
                    {
                        ui.add_space(10.);
                        user_block(ui, text);
                    }
                    if !idle {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("正在回复…");
                        });
                    }
                    if let Some(error) = failed {
                        failure(ui, error, &mut self.connections);
                    }
                });
            ui.spacing_mut().item_spacing.y = 4.;
            let dock = ui.push_id(("chat_editor", &editor_id), |ui| {
                ui.set_width(ui.available_width());
                let model = &mut self.chat.model;
                let level = &mut self.chat.effort;
                let lists = &mut self.model_lists;
                let about = subject.as_ref().map(|s| s.title.as_str());
                if let Some(about) = about {
                    (locate, leave) = subject_marker(ui, about);
                }
                ask = editor.chat(ui, !idle, about, &mut |ui| {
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
        if locate {
            let result = self.locate_subject();
            self.report(result);
        } else if leave {
            let result = self.leave_node_chat();
            self.report(result);
        } else if ask == Some(Ask::Send) {
            let message = editor.text();
            let result = self.send_chat(scope, message);
            self.report(result);
        } else if ask == Some(Ask::Stop) {
            let result = self.stop_reply();
            self.report(result);
        } else if let Some((id, mode)) = action {
            let result = self.handle_proposal(id, mode);
            self.report(result);
        }
    }

    fn send_chat(&mut self, scope: Scope, text: String) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        let project = self.project.as_deref().context("请先打开工程")?;
        let id = match self.chat.current {
            Some(Current::Saved(id)) => id,
            _ => {
                let id = db.create_conversation(&scope, "", None, None, None)?.id;
                self.chat.current = Some(Current::Saved(id));
                id
            }
        };
        self.chat.listed_at = None;
        ensure!(!self.chat.pending.contains_key(&id), "正在回复");
        // Untouched selectors stay unsaved, so the conversation keeps
        // following its node.
        let picked = self.chat.shown.0 != self.chat.model || self.chat.shown.1 != self.chat.effort;
        let workflow = match scope {
            Scope::Architect { .. } => self.open_workflow(),
            Scope::Node { .. } => None,
        };
        let job = Job::launch(
            project,
            Action::Chat {
                conversation: id,
                model: picked.then(|| self.chat.model.clone()),
                effort: picked.then(|| self.chat.effort.clone()),
                service_tier: None,
                workflow,
                text: text.clone(),
            },
        )?;
        let name = match &self.chat.subject {
            _ if !self.chat.title.is_empty() => self.chat.title.clone(),
            Some(subject) => subject.title.clone(),
            None => short(first_line(&text), 20),
        };
        self.chat.failed.remove(&id);
        self.chat.pending.insert(
            id,
            Pending {
                job,
                text,
                name,
                stopping: false,
            },
        );
        if let Some(composer) = &mut self.chat.composer {
            composer.clear();
        }
        self.last_error = None;
        Ok(())
    }

    /// Stops the reply being written in the conversation on show.
    fn stop_reply(&mut self) -> Result<()> {
        let Some(Current::Saved(id)) = self.chat.current else {
            return Ok(());
        };
        if let Some(pending) = self.chat.pending.get_mut(&id) {
            pending.stopping = true;
        }
        self.db.as_ref().context("运行库不可用")?.request_stop(id)?;
        Ok(())
    }

    /// Esc stops the reply too, unless something else is using the keyboard.
    pub(super) fn stop_on_escape(&mut self, ctx: &egui::Context) {
        let Some(Current::Saved(id)) = self.chat.current else {
            return;
        };
        let editor = self.chat.composer.as_ref();
        let elsewhere = ctx.wants_keyboard_input() && !editor.is_some_and(|c| c.typing(ctx));
        let covered = self.detail.is_some()
            || self.chat.renaming.is_some()
            || self.chat.deleting.is_some()
            || ctx.memory(|m| m.any_popup_open());
        if !self.chat.replying(id)
            || editor.is_some_and(composer::Composer::composing)
            || elsewhere
            || covered
            || !ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            || self.canvas.cancel_drag()
        {
            return;
        }
        let result = self.stop_reply();
        self.report(result);
    }

    fn handle_proposal(&mut self, id: i64, mode: Apply) -> Result<()> {
        self.chat.confirm = None;
        if matches!(mode, Apply::Rerun) {
            let Some(Scope::Node {
                run_id: Some(run), ..
            }) = self.chat.scope
            else {
                anyhow::bail!("请从运行记录中打开节点对话后再应用到本次");
            };
            // The run goes back on the canvas to be watched.
            self.end_preview()?;
            return self.launch(Action::ApplyRerun { message: id, run });
        }
        self.settle_typing();
        let project = self.project.clone().context("请选择工程")?;
        // What is about to change, to take back with Ctrl+Z.
        let target = self
            .chat
            .messages
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.message.proposal_json.as_ref())
            .and_then(|p| p["target"].as_str())
            .map(PathBuf::from);
        let before = match (mode, target) {
            (Apply::Workflow, Some(dir)) => Some((
                flow::Workflow::load(&dir)?,
                flow::layout::load(&dir).unwrap_or_default(),
            )),
            _ => None,
        };
        let applied = self
            .db
            .as_ref()
            .context("运行库不可用")?
            .apply(&project, id, mode, &|_| {})?;
        self.chat.version = None;
        let Some(path) = applied.workflow else {
            return Ok(());
        };
        let mut node = match &self.chat.scope {
            Some(Scope::Node { node_id, .. }) => Some(node_id.clone()),
            _ => None,
        };
        self.work.definitions = flow::discover(&project)?;
        let path = self
            .work
            .definitions
            .iter()
            .find(|d| d.path.canonicalize().ok() == path.canonicalize().ok())
            .map_or(path, |w| w.path.clone());
        for (old, new) in &applied.renames {
            self.chat.follow_rename(&path, old, new);
            if node.as_ref() == Some(old) {
                node = Some(new.clone());
            }
        }
        let undoable = before.is_some();
        if let Some((before, placed)) = before {
            self.work
                .sessions
                .entry(path.clone())
                .or_insert_with(|| edit::Session::new(path.clone(), before.clone()))
                .record("已应用提案", before, &placed)?;
        }
        self.load_workflow(path, None)?;
        self.layout.show();
        if let Some(id) = node
            && self.canvas.select_id(&id).is_ok()
        {
            self.choose_node(&id, false)?;
        }
        self.refresh_subject();
        self.status = if undoable {
            "已应用 · Ctrl+Z 撤销".into()
        } else {
            "工作流已保存 · 可从画布底部发起新运行".into()
        };
        Ok(())
    }
}

/// Above the message box of a node conversation: the node under discussion and
/// a way out. Returns whether to locate the node and whether to leave.
fn subject_marker(ui: &mut Ui, title: &str) -> (bool, bool) {
    let t = theme(ui.ctx());
    ui.horizontal(|ui| {
        let text = RichText::new(format!("{}  正在讨论节点：{title}", icon::CHAT_CIRCLE))
            .size(12.)
            .color(t.accent);
        // Leaves room for the button after it.
        ui.spacing_mut().interact_size.x = 0.;
        let width = (ui.available_width() - 30.).max(60.);
        let locate = ui
            .scope(|ui| {
                ui.set_max_width(width);
                ui.add(
                    egui::Button::new(text)
                        .stroke(Stroke::new(1.0_f32, t.accent))
                        .truncate(),
                )
            })
            .inner
            .on_hover_text("在画布上定位该节点")
            .clicked();
        let leave = icon_button_with(ui, icon::X, "回到之前的对话", 22., false).clicked();
        (locate, leave)
    })
    .inner
}

/// What the user said, set off from the replies and shown as typed.
fn user_block(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(theme(ui.ctx()).chip)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(text.trim_end()).wrap().selectable(true));
        });
}

/// Why a question got no reply, and the sign-in if that is what is missing.
fn failure(ui: &mut Ui, error: &str, connections: &mut title_bar::Connections) {
    let t = theme(ui.ctx());
    ui.add_space(10.);
    egui::Frame::new()
        .stroke(Stroke::new(1.0_f32, t.fail))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let provider = Provider::to_sign_in(error);
            let heading = match provider {
                Some(p) => format!("没有发出去：{} 的登录已失效", p.name()),
                None => "这次没有收到回复".into(),
            };
            ui.colored_label(t.fail, format!("{}  {heading}", icon::WARNING_CIRCLE));
            match provider {
                Some(provider) => {
                    ui.weak("你写的内容还在输入框里，登录后再点一次发送。");
                    connections.sign_in(ui, provider);
                }
                None => {
                    ui.add(egui::Label::new(error).wrap().selectable(true));
                    ui.weak("你写的内容还在输入框里，可以再点一次发送。");
                }
            }
        });
}

/// What the model did about a question. It is listed while the reply is being
/// written and if none came; once one has, it folds into a line.
fn turn(ui: &mut Ui, asked: &SavedMessage, replied: bool, running: bool) {
    let t = theme(ui.ctx());
    let id = egui::Id::new(("turn", asked.id));
    let mut listed = !replied;
    if replied && !asked.process.is_empty() {
        ui.add_space(6.);
        listed = fold(ui, id, &flow::summary(&asked.process), t.fg2, false);
    }
    if listed {
        for (i, activity) in asked.process.iter().enumerate() {
            ui.add_space(4.);
            match activity {
                Activity::Note { text } => prose_block(ui, (asked.id, i), text),
                Activity::Tool {
                    label,
                    detail,
                    failed,
                } => {
                    let color = if *failed { t.fail } else { t.fg2 };
                    if fold(ui, id.with(i), label, color, *failed) && !detail.is_empty() {
                        code_block(ui, (asked.id, i), detail);
                    }
                }
            }
        }
    }
    if asked.stopped {
        ui.add_space(4.);
        ui.label(RichText::new("已停止").size(12.).color(t.fg3));
    } else if !replied && !running {
        ui.add_space(4.);
        ui.label(RichText::new("没有收到回复").size(12.).color(t.fg3));
    }
}

/// A line that opens and closes what is under it. Returns whether it is open.
/// It is cut to the width unless `whole`, which wraps it: a failure's reason
/// ends its line and has to be seen.
pub(super) fn fold(
    ui: &mut Ui,
    id: egui::Id,
    text: &str,
    color: egui::Color32,
    whole: bool,
) -> bool {
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let caret = if open {
        icon::CARET_DOWN
    } else {
        icon::CARET_RIGHT
    };
    let line = RichText::new(format!("{caret}  {text}"))
        .size(12.)
        .color(color);
    let mode = if whole {
        egui::TextWrapMode::Wrap
    } else {
        egui::TextWrapMode::Truncate
    };
    let label = egui::Label::new(line)
        .wrap_mode(mode)
        .selectable(false)
        .sense(egui::Sense::click());
    if ui
        .add(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    open
}

/// What a proposal does, line by line, and the buttons to decide it.
fn proposal_card(
    ui: &mut Ui,
    id: i64,
    p: &serde_json::Value,
    can_replay: bool,
    idle: bool,
    confirm: &mut Option<i64>,
) -> Option<(i64, Apply)> {
    let t = theme(ui.ctx());
    let current = p["kind"] == "propose_workflow";
    ui.add_space(6.);
    for change in p["changes"].as_array().into_iter().flatten() {
        let line = format!("• {}", change.as_str().unwrap_or_default());
        ui.add(egui::Label::new(line).wrap().selectable(true));
    }
    if let Some(diff) = p["diff"].as_str()
        && fold(ui, egui::Id::new(("diff", id)), "完整差异", t.fg2, false)
    {
        code_block(ui, ("proposal", id), diff);
    }
    if p["status"] != "pending" {
        ui.weak(match p["status"].as_str() {
            Some("applied") => "已应用",
            Some("rerun") => "已用于本次运行",
            Some("ignored") => "已忽略",
            _ => "已被新提案替换",
        });
        return None;
    }
    if !current {
        ui.weak("这是旧版提案，请让 AI 重新提一次。");
    }
    ui.add_enabled_ui(idle, |ui| {
        if current && button(ui, "应用", ButtonKind::Primary).clicked() {
            return Some((id, Apply::Workflow));
        }
        if current && can_replay && p["step"].is_i64() {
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
                    return Some((id, Apply::Rerun));
                }
            } else if button(ui, "只用于这次并重跑", ButtonKind::Secondary).clicked() {
                *confirm = Some(id);
            }
        }
        button(ui, "忽略", ButtonKind::Ghost)
            .clicked()
            .then_some((id, Apply::Ignore))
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
                for caption in ["三步流程方案", "应用", "忽略", "发送"] {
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

    #[test]
    fn a_proposal_reads_as_lines_and_an_old_one_still_shows() -> Result<()> {
        use super::super::probe::Probe;
        let root = tempfile::tempdir()?;
        sys::git(root.path(), &["init"])?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let mut ui = Probe::new(&ctx);
        ui.size = vec2(1180., 900.);
        ui.settle(&mut app);
        // An example fills the box without sending.
        let at = ui.find(|text, _| text == "帮我做一个写周报的流程");
        ui.click(&mut app, at);
        assert_eq!(
            app.chat.composer.as_ref().unwrap().text(),
            "帮我做一个写周报的流程"
        );
        assert!(app.chat.pending.is_empty());

        let scope = app.chat.scope.clone().unwrap();
        let db = app.db.as_ref().unwrap();
        let id = db.latest_or_create(&scope)?;
        for proposal in [
            json!({"kind":"propose_node","status":"pending","diff":"@@ body @@\n- 旧\n+ 新","change":{}}),
            json!({"kind":"propose_workflow","status":"applied","diff":"完整","change":{},
                "changes":["「验收」：最多打回 2 次 → 3 次"]}),
        ] {
            db.append_message(
                id,
                &flow::Message {
                    role: Speaker::Assistant,
                    content: "改动说明".into(),
                    proposal_json: Some(proposal),
                },
            )?;
        }
        app.open_chat(Current::Saved(id))?;
        ui.settle(&mut app);
        for part in [
            "这是旧版提案",
            "忽略",
            "• 「验收」：最多打回 2 次 → 3 次",
            "已应用",
            "完整差异",
        ] {
            assert!(ui.shows(part), "缺少 {part} {:?}", ui.labels());
        }
        assert!(!ui.shows("+ 新"));
        let at = ui.find(|text, _| text.contains("完整差异"));
        ui.click(&mut app, at);
        assert!(ui.shows("+ 新"), "{:?}", ui.labels());
        Ok(())
    }

    #[test]
    fn a_node_conversation_is_named_marked_and_left_by_clicking() -> Result<()> {
        use super::super::probe::Probe;
        let root = tempfile::tempdir()?;
        sys::git(root.path(), &["init"])?;
        flow::Workflow::load(Path::new("workflows/weft-dev"))?
            .save(&root.path().join("workflows/weft-dev"))?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let mut ui = Probe::new(&ctx);
        ui.settle(&mut app);
        let before = app.chat.current.clone();
        let node = app.work.view.as_ref().unwrap().workflow.nodes[0].clone();
        let other = app.work.view.as_ref().unwrap().workflow.nodes[1].clone();

        let at = ui.find(|text, _| text == node.title);
        ui.click(&mut app, at);
        let at = ui.find(|text, _| text.contains("就此节点对话"));
        ui.click(&mut app, at);
        let marker = format!("正在讨论节点：{}", node.title);
        let detail = format!("节点对话 · Weft 开发 · {} · 工作流定义", node.id);
        let bar = format!(
            "{}  /  {}",
            app.project.as_ref().unwrap().file_name().unwrap().to_string_lossy(),
            node.title
        );
        assert_eq!(app.chat.current_name(), node.title);
        assert_eq!(app.canvas.talking.as_deref(), Some(node.id.as_str()));
        ui.type_text(&mut app, "直接输入");
        assert_eq!(app.chat.composer.as_ref().unwrap().text(), "直接输入");
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                ui.size = size;
                ui.settle(&mut app);
                for part in [&marker, &detail, &bar] {
                    assert!(ui.shows(part), "缺少 {part} {:?}", ui.labels());
                }
            }
        }
        ui.size = vec2(1180., 760.);
        ui.settle(&mut app);

        // The marker brings the node back after another one was chosen.
        app.choose_node(&other.id, false)?;
        app.layout.open = false;
        ui.settle(&mut app);
        assert!(ui.shows(&marker));
        let at = ui.find(|text, _| text.contains("正在讨论节点"));
        ui.click(&mut app, at);
        assert!(app.layout.open);
        assert_eq!(app.canvas.selected_id(), Some(node.id.as_str()));

        // Once stored it goes by the same name in the list, until renamed.
        let scope = app.chat.scope.clone().unwrap();
        let db = app.db.as_ref().unwrap();
        let id = db.create_conversation(&scope, "", None, None, None)?.id;
        app.chat.listed_at = None;
        app.open_chat(Current::Saved(id))?;
        ui.settle(&mut app);
        ui.find(|text, at| text == node.title && at.x < LEFT_WIDTH);
        assert!(ui.shows(&bar), "{:?}", ui.labels());
        app.rename_chat(id, "我起的名字")?;
        ui.settle(&mut app);
        ui.find(|text, at| text == "我起的名字" && at.x < LEFT_WIDTH);
        assert!(ui.shows(&marker) && ui.shows("/  我起的名字"));

        // The cross beside the marker goes back to the conversation before.
        let row = ui.find(|text, _| text.contains("正在讨论节点")).y;
        let at = ui.find(|text, at| text == icon::X && (at.y - row).abs() < 6.);
        ui.click(&mut app, at);
        assert_eq!(app.chat.current, before);
        assert!(!ui.shows("正在讨论节点"));
        assert_eq!(app.canvas.talking, None);
        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn a_failed_reply_is_told_in_its_conversation_with_the_way_to_sign_in() -> Result<()> {
        use super::super::probe::Probe;
        let root = tempfile::tempdir()?;
        sys::git(root.path(), &["init"])?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let scope = Scope::Architect {
            project: app.project.clone().unwrap(),
        };
        let id = app.db.as_ref().unwrap().latest_or_create(&scope)?;
        app.open_chat(Current::Saved(id))?;
        let mut ui = Probe::new(&ctx);
        ui.size = vec2(2560., 1400.);
        ui.settle(&mut app);
        // Stands in for the CLI: fails the way it reports a failure.
        let fail = |app: &mut App, ui: &mut Probe, error: &str| -> Result<()> {
            let reply = root.path().join("reply.json");
            std::fs::write(&reply, json!({"error":error}).to_string())?;
            let script = root.path().join("fail.cmd");
            std::fs::write(&script, format!("@type \"{}\"\r\n@exit /b 1\r\n", reply.display()))?;
            let job = Job::spawn(sys::command(&script), root.path(), Action::Resume(1, false))?;
            app.chat.composer.as_mut().unwrap().clear();
            app.chat.pending.insert(
                id,
                Pending {
                    job,
                    text: "把这套流程总结成图".into(),
                    name: "甲".into(),
                    stopping: false,
                },
            );
            let deadline = Instant::now() + Duration::from_secs(20);
            while !app.chat.pending.is_empty() {
                ensure!(Instant::now() < deadline, "后台没有结束");
                std::thread::sleep(Duration::from_millis(20));
                ui.settle(app);
            }
            ui.settle(app);
            Ok(())
        };
        fail(&mut app, &mut ui, "Claude 未登录订阅 OAuth，请运行 weft-cli auth login claude")?;
        for part in ["Claude 的登录已失效", "登录 Claude", "还在输入框里"] {
            assert!(ui.shows(part), "缺少 {part} {:?}", ui.labels());
        }
        assert_eq!(app.chat.composer.as_ref().unwrap().text(), "把这套流程总结成图");
        assert!(app.last_error.is_none(), "{:?}", app.last_error);

        fail(&mut app, &mut ui, "GPT 执行失败：连接中断")?;
        assert!(ui.shows("GPT 执行失败：连接中断") && !ui.shows("登录 GPT"), "{:?}", ui.labels());

        // Behind a panel over the conversation it is told at the top as well.
        app.layout.open = true;
        app.layout.max = true;
        fail(&mut app, &mut ui, "GPT 执行失败：连接中断")?;
        assert!(app.last_error.as_ref().unwrap().contains("回复失败"));
        Ok(())
    }

    #[test]
    fn a_turn_folds_once_replied_and_a_running_one_is_stopped_by_button_or_esc() -> Result<()> {
        use super::super::probe::Probe;
        use fs2::FileExt;
        let root = tempfile::tempdir()?;
        sys::git(root.path(), &["init"])?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let home = app._isolated.path().to_owned();
        let scope = Scope::Architect {
            project: app.project.clone().unwrap(),
        };
        let db = app.db.as_ref().unwrap();
        let id = db.latest_or_create(&scope)?;
        let say = |role, content: &str| {
            db.append_message(
                id,
                &flow::Message {
                    role,
                    content: content.into(),
                    proposal_json: None,
                },
            )
        };
        let events = rusqlite::Connection::open(home.join("flow.sqlite"))?;
        let did = |message: i64, label: &str| {
            events.execute(
                "INSERT INTO turn_events(message,kind,payload) VALUES(?,'tool',?)",
                rusqlite::params![
                    message,
                    json!({"id":label,"label":label,"detail":format!("{label} 的细节")}).to_string()
                ],
            )
        };
        let asked = say(Speaker::User, "第一个问题")?;
        did(asked, "读取 甲.rs")?;
        let reply: String = (1..=30).map(|i| format!("第 {i} 行\n\n")).collect();
        say(Speaker::Assistant, &reply)?;
        let asked = say(Speaker::User, "第二个问题")?;
        did(asked, "运行 cargo test")?;
        // Held as the process writing the reply holds it.
        std::fs::create_dir_all(home.join("chats"))?;
        let lock = std::fs::File::create(home.join("chats").join(format!("{id}.lock")))?;
        lock.lock_exclusive()?;
        app.open_chat(Current::Saved(id))?;
        let mut ui = Probe::new(&ctx);
        ui.size = vec2(1180., 2400.);
        ui.settle(&mut app);
        for part in ["用了 1 次工具", "第 30 行", "运行 cargo test", "正在回复", "停止"] {
            assert!(ui.shows(part), "缺少 {part} {:?}", ui.labels());
        }
        assert!(!ui.shows("读取 甲.rs") && !ui.shows("展开"), "{:?}", ui.labels());

        let at = ui.find(|text, _| text.contains("用了 1 次工具"));
        ui.click(&mut app, at);
        let at = ui.find(|text, _| text.contains("读取 甲.rs"));
        ui.click(&mut app, at);
        assert!(ui.shows("读取 甲.rs 的细节"), "{:?}", ui.labels());

        let asked_to_stop = home.join("chats").join(format!("{id}.stop"));
        let at = ui.find(|text, _| text.ends_with("停止"));
        ui.click(&mut app, at);
        assert!(asked_to_stop.exists());
        std::fs::remove_file(&asked_to_stop)?;
        ui.key(&mut app, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(asked_to_stop.exists());
        Ok(())
    }
}
