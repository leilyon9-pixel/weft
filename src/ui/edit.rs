//! Direct editing of the definition on show. Every change goes through the one
//! session of its workflow, which saves it and can take it back.

use super::*;
use anyhow::{Context, ensure};
use std::collections::BTreeMap;
use weft::flow::{
    Kind, Link, NodeEdit, OnFail, Workflow,
    layout::{self, Layout},
};

/// How many steps a workflow can be taken back.
const HISTORY: usize = 100;

const CHANGED_ELSEWHERE: &str = "文件已在别处修改，无法撤销；请重新读取工作流";

/// Positions to write: where a node goes, or that it has none.
type Placing = BTreeMap<String, Option<[i32; 2]>>;

/// Where each node a change moved stood before and after it.
type Moves = BTreeMap<String, (Option<[i32; 2]>, Option<[i32; 2]>)>;

struct Change {
    label: String,
    /// The definition before and after. Absent when only positions changed.
    definition: Option<(Workflow, Workflow)>,
    moves: Moves,
}

/// The editing of one workflow directory, kept while the window is open.
pub(super) struct Session {
    dir: PathBuf,
    /// What the directory holds, as last read.
    pub doc: Workflow,
    /// Positions that could not be written to layout.json.
    unwritten: Placing,
    undo: Vec<Change>,
    redo: Vec<Change>,
}

impl Session {
    pub(super) fn new(dir: PathBuf, doc: Workflow) -> Self {
        Self {
            dir,
            doc,
            unwritten: Placing::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub(super) fn on_disk(&self, id: &str) -> bool {
        self.doc.node(id).is_ok()
    }

    /// Takes in what the directory holds now. A change made elsewhere ends the
    /// history.
    pub(super) fn sync(&mut self, fresh: Workflow) {
        if !fresh.same_as(&self.doc) {
            self.undo.clear();
            self.redo.clear();
            self.doc = fresh;
        }
    }

    /// What the node the directory calls `id` is called on show: the same.
    pub(super) fn shown_id(&self, id: &str) -> String {
        id.to_owned()
    }

    /// The positions to show: layout.json with what is not written over it.
    pub(super) fn positions(&self) -> (Layout, Option<String>) {
        let (mut found, error) = match layout::load(&self.dir) {
            Ok(positions) => (positions, None),
            Err(e) => (
                Layout::new(),
                Some(format!("节点位置没有读到，按自动排列显示：{e:#}")),
            ),
        };
        for (id, position) in &self.unwritten {
            match position {
                Some(position) => found.insert(id.clone(), *position),
                None => found.remove(id),
            };
        }
        (found, error)
    }

    /// Writes positions. Returns why they could not be.
    fn place(&mut self, changes: Placing, others: Layout) -> Option<String> {
        match layout::record(&self.dir, &changes, &others) {
            Ok(()) => {
                for id in changes.keys() {
                    self.unwritten.remove(id);
                }
                None
            }
            Err(error) => {
                self.unwritten.extend(changes);
                Some(format!("节点位置没有保存，仅本次有效：{error:#}"))
            }
        }
    }

    /// Saves `next`; one the engine will not save is refused whole.
    fn commit(&mut self, next: Workflow) -> Result<()> {
        if !next.same_as(&self.doc) {
            next.save_checked(&self.dir, Some(&self.doc))?;
            self.doc = Workflow::load(&self.dir)?;
        }
        Ok(())
    }

    /// Takes in a change that was just saved on the user's say, so that it can
    /// be taken back like one made here. `before` and `placed` are the
    /// definition and positions it replaced.
    pub(super) fn record(&mut self, label: &str, before: Workflow, placed: &Layout) -> Result<()> {
        self.sync(before.clone());
        self.doc = Workflow::load(&self.dir)?;
        let now = layout::load(&self.dir).unwrap_or_default();
        let moves: Moves = placed
            .keys()
            .chain(now.keys())
            .map(|id| {
                let ends = (placed.get(id).copied(), now.get(id).copied());
                (id.clone(), ends)
            })
            .filter(|(_, (a, b))| a != b)
            .collect();
        self.remember(Change {
            label: label.into(),
            definition: Some((before, self.doc.clone())),
            moves,
        });
        Ok(())
    }

    fn remember(&mut self, change: Change) {
        self.redo.clear();
        self.undo.push(change);
        if self.undo.len() > HISTORY {
            self.undo.remove(0);
        }
    }

    /// Applies `edit` to the definition. `shown` is where every card stands,
    /// and `at` where a node the edit adds goes. Returns also why positions
    /// could not be written.
    fn edit<T>(
        &mut self,
        label: &str,
        shown: &Layout,
        at: Option<[i32; 2]>,
        edit: impl FnOnce(&mut Workflow) -> Result<T>,
    ) -> Result<(T, Option<String>)> {
        let before = self.doc.clone();
        let mut next = before.clone();
        let out = edit(&mut next)?;
        if next.same_as(&before) {
            return Ok((out, None));
        }
        let mut moves = Moves::new();
        for node in &before.nodes {
            if next.node(&node.id).is_err() {
                moves.insert(node.id.clone(), (shown.get(&node.id).copied(), None));
            }
        }
        for node in &next.nodes {
            if before.node(&node.id).is_err() {
                moves.insert(node.id.clone(), (None, at));
            }
        }
        self.commit(next)?;
        let changes: Placing = moves.iter().map(|(id, m)| (id.clone(), m.1)).collect();
        let others = shown
            .iter()
            .filter(|(id, _)| !moves.contains_key(*id))
            .map(|(id, position)| (id.clone(), *position))
            .collect();
        let error = self.place(changes, others);
        self.remember(Change {
            label: label.into(),
            definition: Some((before, self.doc.clone())),
            moves,
        });
        Ok((out, error))
    }

    /// Records a change of positions alone, and writes it.
    fn move_nodes(&mut self, label: &str, moves: Moves, others: Layout) -> Option<String> {
        if moves.values().all(|(from, to)| from == to) {
            return None;
        }
        let changes = moves.iter().map(|(id, m)| (id.clone(), m.1)).collect();
        let error = self.place(changes, others);
        self.remember(Change {
            label: label.into(),
            definition: None,
            moves,
        });
        error
    }

    /// Forgets every position, a file that cannot be read included.
    fn arrange(&mut self) -> Option<String> {
        let moves: Moves = self
            .positions()
            .0
            .into_iter()
            .map(|(id, position)| (id, (Some(position), None)))
            .collect();
        let cleared = layout::clear(&self.dir);
        self.unwritten.clear();
        if cleared.is_err() {
            self.unwritten
                .extend(moves.keys().map(|id| (id.clone(), None)));
        }
        if !moves.is_empty() {
            self.remember(Change {
                label: "已自动排列".into(),
                definition: None,
                moves,
            });
        }
        cleared
            .err()
            .map(|e| format!("节点位置没有清除，仅本次有效：{e:#}"))
    }

    /// Takes the last step back, or redoes the last one taken back. Without
    /// `definition` only a change of positions may be.
    fn step(&mut self, redo: bool, definition: bool) -> Result<Option<(String, Option<String>)>> {
        let stack = if redo { &self.redo } else { &self.undo };
        let Some(change) = stack.last() else {
            return Ok(None);
        };
        let target = match &change.definition {
            Some((before, after)) => {
                ensure!(definition, "这一步改的是工作流定义，请切回定义视图后再撤销");
                let fresh = Workflow::load(&self.dir).context(CHANGED_ELSEWHERE)?;
                ensure!(fresh.same_as(&self.doc), CHANGED_ELSEWHERE);
                Some((if redo { after } else { before }).clone())
            }
            None => None,
        };
        let shown = self.positions().0;
        let ends = |m: &(Option<[i32; 2]>, Option<[i32; 2]>)| {
            if redo { (m.0, m.1) } else { (m.1, m.0) }
        };
        ensure!(
            change
                .moves
                .iter()
                .all(|(id, m)| shown.get(id).copied() == ends(m).0),
            CHANGED_ELSEWHERE
        );
        let changes: Placing = change
            .moves
            .iter()
            .map(|(id, m)| (id.clone(), ends(m).1))
            .collect();
        if let Some(target) = target {
            self.commit(target)?;
        }
        let error = self.place(changes, Layout::new());
        let (from, to) = match redo {
            true => (&mut self.redo, &mut self.undo),
            false => (&mut self.undo, &mut self.redo),
        };
        let change = from.pop().context("没有可撤销的改动")?;
        let label = change.label.clone();
        to.push(change);
        Ok(Some((label, error)))
    }
}

/// A node's title being typed over its card.
pub(super) struct Typing {
    dir: PathBuf,
    node: String,
    text: String,
    /// The box has yet to take the keyboard.
    fresh: bool,
}

#[derive(Clone)]
pub(super) enum NewNode {
    Kind(Kind),
    /// A shared role, `<id>@<version>`.
    Shared(String),
}

/// What the user asked of the canvas, from a menu, a key or a drag.
pub(super) enum Command {
    /// Where on the canvas, or in the middle of the view.
    Add(NewNode, Option<egui::Pos2>),
    Arrange,
    Talk(String),
    ConnectFrom(String),
    Copy(String),
    Delete(String),
    Rename(String),
    Rerun(String),
    Link(String, String),
    DeleteEdge(canvas::SelectedEdge),
    Retype(canvas::SelectedEdge),
}

impl App {
    /// Whether the definition on show can be changed: not a run or a preview.
    pub(super) fn editable(&self) -> bool {
        self.work.run_id.is_none() && self.work.dir.is_some() && self.work.view.is_some()
    }

    /// The session of the workflow on show.
    pub(super) fn session(&self) -> Option<&Session> {
        self.work.sessions.get(self.work.dir.as_ref()?)
    }

    pub(super) fn perform(&mut self, command: Command) {
        match command {
            Command::Add(new, at) => self.add_node(new, at),
            Command::Arrange => self.arrange(),
            Command::Talk(id) => {
                let result = self.open_node_chat(id);
                self.report(result);
            }
            Command::ConnectFrom(id) => {
                if self.editable() {
                    self.canvas.connect_from = Some(id);
                    self.status =
                        "连线模式：点击画布中的目标节点建立连线，按 Esc 取消".into();
                }
            }
            Command::Copy(id) => self.copy_node(&id),
            Command::Delete(id) => self.delete_node(&id),
            Command::Rename(id) => self.start_rename(&id),
            Command::Rerun(id) => {
                let result = self.choose_node(&id, false);
                self.layout.show();
                self.work.inspect.confirm_rerun = result.is_ok();
                self.report(result);
            }
            Command::Link(from, to) => self.link_nodes(&from, &to),
            Command::DeleteEdge(edge) => self.delete_edge(&edge),
            Command::Retype(edge) => self.retype_edge(&edge),
        }
    }

    /// Opens the title box on a node's card, with the old title chosen.
    fn start_rename(&mut self, id: &str) {
        self.settle_typing();
        let Some(dir) = self.work.dir.clone().filter(|_| self.editable()) else {
            return;
        };
        let Some(view) = &self.work.view else { return };
        let Ok(node) = view.workflow.node(id) else {
            return;
        };
        self.work.typing = Some(Typing {
            dir,
            node: id.into(),
            text: node.title.clone(),
            fresh: true,
        });
    }

    /// Draws the title box over its card. Enter or a click elsewhere saves,
    /// Escape gives up.
    pub(super) fn title_box(&mut self, ui: &mut egui::Ui) {
        let Some(typing) = &mut self.work.typing else {
            return;
        };
        let rect = self
            .canvas
            .title_rect(&typing.node)
            .filter(|_| self.work.run_id.is_none());
        let Some(rect) = rect else {
            self.settle_typing();
            return;
        };
        let id = egui::Id::new("node_title");
        let fresh = std::mem::take(&mut typing.fresh);
        if fresh {
            // The box may have been another node's, and undoing in it must not
            // bring back that one's text.
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            state.clear_undoer();
            let all = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(typing.text.chars().count()),
            );
            state.cursor.set_char_range(Some(all));
            state.store(ui.ctx(), id);
        }
        let response = ui.put(rect, egui::TextEdit::singleline(&mut typing.text).id(id));
        if fresh {
            response.request_focus();
        } else if !response.has_focus() || ui.input(|i| i.viewport().close_requested()) {
            self.settle_typing();
        }
    }

    /// Saves the title being typed, if any; an empty one changes nothing.
    pub(super) fn settle_typing(&mut self) {
        let Some(Typing {
            dir, node, text, ..
        }) = self.work.typing.take()
        else {
            return;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let edit = NodeEdit {
            title: Some(text),
            ..Default::default()
        };
        let label = format!("已改{}的标题", self.node_name(&node));
        let result = self.change_in(&dir, &label, None, |w| w.edit_node_full(&node, edit));
        self.report(result);
    }

    /// One edit of the definition on show.
    pub(super) fn change<T>(
        &mut self,
        label: &str,
        edit: impl FnOnce(&mut Workflow) -> Result<T>,
    ) -> Option<T> {
        // A text still being typed is a step of its own, before this one.
        self.settle_typing();
        if !self.editable() {
            return None;
        }
        let dir = self.work.dir.clone()?;
        match self.change_in(&dir, label, None, edit) {
            Ok(out) => Some(out),
            Err(e) => {
                self.report(Err(e));
                None
            }
        }
    }

    pub(super) fn change_in<T>(
        &mut self,
        dir: &Path,
        label: &str,
        at: Option<[i32; 2]>,
        edit: impl FnOnce(&mut Workflow) -> Result<T>,
    ) -> Result<T> {
        let shown = self.work.dir.as_deref() == Some(dir) && self.work.run_id.is_none();
        let positions = if shown {
            self.canvas.positions()
        } else {
            Layout::new()
        };
        let session = self
            .work
            .sessions
            .get_mut(dir)
            .context("工作流没有打开")?;
        let (out, error) = session.edit(label, &positions, at, edit)?;
        self.after_change(dir, format!("{label} · Ctrl+Z 撤销"), error);
        Ok(out)
    }

    /// Redraws after a change and says how it stands.
    fn after_change(&mut self, dir: &Path, said: String, error: Option<String>) {
        self.work.layout_error = error;
        self.last_error = None;
        if self.work.dir.as_deref() != Some(dir) {
            return;
        }
        let shown = self.show_session();
        self.update_status();
        self.status = said;
        if let Some(error) = &self.work.layout_error {
            self.status = format!("{error}  ·  {}", self.status);
        }
        self.report(shown);
    }

    fn add_node(&mut self, new: NewNode, at: Option<egui::Pos2>) {
        if !self.editable() {
            return;
        }
        let (Some(dir), Some(project)) = (self.work.dir.clone(), self.project.clone()) else {
            return;
        };
        let at = self.canvas.room_for(at);
        let from = dir.clone();
        let added = self.change_in(&dir, "已新建节点", Some(at), |w| match new {
            NewNode::Kind(kind) => w.add_default_node(&from, kind),
            NewNode::Shared(spec) => w.add_shared_node(&from, &project, &spec),
        });
        match added {
            Ok(id) => self.select_new(&id),
            Err(e) => self.report(Err(e)),
        }
    }

    /// Selects a node just made, with its title ready to type over.
    fn select_new(&mut self, id: &str) {
        let result = self.choose_node(id, false);
        self.layout.show();
        self.report(result);
        self.start_rename(id);
    }

    fn copy_node(&mut self, id: &str) {
        let Some(dir) = self.work.dir.clone().filter(|_| self.editable()) else {
            return;
        };
        let Some(&[x, y]) = self.canvas.positions().get(id) else {
            return;
        };
        let at = [x, y].map(|c| (c + 24).min(layout::LIMIT));
        let from = dir.clone();
        let label = format!("已复制{}", self.node_name(id));
        let added = self.change_in(&dir, &label, Some(at), |w| {
            let new = w.free_id(&from, id);
            w.copy_node(id, &new)?;
            Ok(new)
        });
        let result = added.and_then(|new| self.choose_node(&new, false));
        self.report(result);
    }

    pub(super) fn delete_node(&mut self, id: &str) {
        let label = format!("已删除{}", self.node_name(id));
        let Some(removal) = self.change(&label, |w| w.remove_node(id)) else {
            return;
        };
        if !removal.cleared_back_edges.is_empty() {
            let cleared = removal
                .cleared_back_edges
                .iter()
                .map(|id| self.node_name(id))
                .collect::<String>();
            self.status = format!("{} · 一并清掉了{cleared}的打回线", self.status);
        }
    }

    /// The node on show as a name in a sentence.
    fn node_name(&self, id: &str) -> String {
        match &self.work.view {
            Some(view) => inspector::named(&view.workflow, id),
            None => format!("「{id}」"),
        }
    }

    fn link_nodes(&mut self, from: &str, to: &str) {
        let Some(dir) = self.work.dir.clone() else {
            return;
        };
        let label = format!("已连接{} → {}", self.node_name(from), self.node_name(to));
        if let Some(link) = self.change(&label, |w| w.link(&dir, from, to)) {
            self.select_edge(from, to, link == Link::Return);
        }
    }

    pub(super) fn select_edge(&mut self, from: &str, to: &str, back: bool) {
        self.canvas.selected = None;
        self.canvas.selected_edge = Some(canvas::SelectedEdge {
            from: from.into(),
            to: to.into(),
            back,
        });
        self.work.follow = false;
    }

    pub(super) fn delete_edge(&mut self, edge: &canvas::SelectedEdge) {
        let label = format!(
            "已删除连线{} → {}",
            self.node_name(&edge.from),
            self.node_name(&edge.to)
        );
        self.change(&label, |w| {
            if edge.back {
                w.set_on_fail(&edge.from, None)
            } else {
                w.disconnect(&edge.from, &edge.to, None)
            }
        });
    }

    /// A return edge becomes the data line it runs against, and a data line
    /// gains the return edge that runs against it.
    fn retype_edge(&mut self, edge: &canvas::SelectedEdge) {
        let (from, to) = (edge.from.as_str(), edge.to.as_str());
        if edge.back {
            // The data it stands for already flows: `from` depends on `to`,
            // directly or through other nodes.
            if self
                .change("已改为传递线", |w| w.set_on_fail(from, None))
                .is_some()
                && self.work.view.as_ref().is_some_and(|view| {
                    view.edges
                        .iter()
                        .any(|e| e.from == to && e.to == from && !e.back)
                })
            {
                self.select_edge(to, from, false);
            }
        } else {
            let name = self.node_name(to);
            let added = self
                .change("已改为打回线", |w| {
                    ensure!(
                        w.node(to)?.on_fail.is_none(),
                        "{name}已经有打回线，请选中那条修改"
                    );
                    w.set_on_fail(
                        to,
                        Some(OnFail {
                            goto: from.into(),
                            max: 2,
                            send: Vec::new(),
                            keep_best: None,
                        }),
                    )
                })
                .is_some();
            if added {
                self.select_edge(to, from, true);
            }
        }
    }

    pub(super) fn undo(&mut self, redo: bool) {
        let definition = self.work.run_id.is_none();
        let Some(dir) = self.work.dir.clone() else {
            return;
        };
        let Some(session) = self.work.sessions.get_mut(&dir) else {
            return;
        };
        let word = if redo { "重做" } else { "撤销" };
        match session.step(redo, definition) {
            Ok(Some((label, error))) => {
                let said = format!("已{word}：{}", label.trim_start_matches('已'));
                self.after_change(&dir, said, error);
            }
            Ok(None) => self.status = format!("没有可{word}的改动"),
            Err(e) => self.report(Err(e)),
        }
    }

    /// Remembers where a drag set a node down. A run writes to the workflow it
    /// came from; a proposal preview only keeps it on screen.
    pub(super) fn keep_position(&mut self, id: &str, start: [i32; 2]) {
        // Moving a card of an earlier version changes nothing.
        if self.work.shown.is_some() {
            return;
        }
        let positions = self.canvas.positions();
        let (Some(view), Some(&position)) = (&mut self.work.view, positions.get(id)) else {
            return;
        };
        // The others are written down too, so that none of them shifts to keep
        // out of the way of the one moved.
        let others: Layout = positions
            .into_iter()
            .filter(|(other, _)| other != id)
            .collect();
        for (other, position) in &others {
            view.layout.entry(other.clone()).or_insert(*position);
        }
        view.layout.insert(id.into(), position);
        if let Some(session) = self
            .work
            .dir
            .as_ref()
            .and_then(|dir| self.work.sessions.get_mut(dir))
        {
            let moves = [(id.to_owned(), (Some(start), Some(position)))].into();
            self.work.layout_error = session.move_nodes("已移动节点", moves, others);
        }
        self.update_status();
    }

    /// Forgets the positions set by hand.
    pub(super) fn arrange(&mut self) {
        let Some(view) = &mut self.work.view else {
            return;
        };
        let session = self
            .work
            .dir
            .as_ref()
            .and_then(|dir| self.work.sessions.get_mut(dir));
        if let Some(session) = session {
            self.work.layout_error = session.arrange();
        }
        view.layout.clear();
        let (view, mut canvas) = match self.work.run_id {
            Some(id) => match self.draw_run(id, &Layout::new()) {
                Ok(drawn) => drawn,
                Err(e) => return self.report(Err(e)),
            },
            None => (view.clone(), canvas::Canvas::from_view(view)),
        };
        self.work.view = Some(view);
        canvas.keep_view(&self.canvas);
        canvas.fit();
        self.canvas = canvas;
        self.update_status();
    }

    /// The keys that change the definition on show.
    pub(super) fn editing_keys(&mut self, ctx: &egui::Context) {
        let key = |modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        let command = egui::Modifiers::COMMAND;
        // The longer shortcut first: the shorter one matches it too.
        if key(command | egui::Modifiers::SHIFT, egui::Key::Z) || key(command, egui::Key::Y) {
            self.undo(true);
        } else if key(command, egui::Key::Z) {
            self.undo(false);
        } else if key(egui::Modifiers::NONE, egui::Key::Delete) && self.editable() {
            if let Some(edge) = self.canvas.selected_edge.clone() {
                self.delete_edge(&edge);
            } else if let Some(id) = self.canvas.selected_id().map(str::to_owned) {
                self.delete_node(&id);
            }
        }
    }
}

#[cfg(test)]
pub(in crate::ui) mod tests {
    use super::super::canvas::tests::{at, move_node, window};
    use super::super::probe::Probe;
    use super::*;
    use weft::flow::NodeEdit;
    use egui::{Key, Modifiers, Pos2, vec2};

    pub(in crate::ui) fn menu(ui: &mut Probe, app: &mut App, at: Pos2, item: &str) {
        ui.right_click(app, at);
        let entry = ui.find(|text, _| text == item);
        ui.click(app, entry);
    }

    /// A spot of the canvas with no card or line near it.
    fn blank(app: &App) -> Pos2 {
        app.canvas.viewport().left_top() + vec2(24., 40.)
    }

    fn undo(ui: &mut Probe, app: &mut App) {
        ui.key(app, Key::Z, Modifiers::COMMAND);
    }

    fn redo(ui: &mut Probe, app: &mut App) {
        ui.key(app, Key::Y, Modifiers::COMMAND);
    }

    /// The bottom port of a card.
    fn port(app: &App, id: &str) -> Pos2 {
        at(app, id) + vec2(0., design::CARD.y * app.canvas.zoom() * 0.5)
    }

    fn draw_line(ui: &mut Probe, app: &mut App, from: &str, to: &str) {
        // With nothing chosen the canvas has the whole panel.
        app.canvas.selected = None;
        app.canvas.selected_edge = None;
        ui.settle(app);
        app.canvas.fit();
        ui.settle(app);
        assert!(app.canvas.zoom() >= 0.5, "{}", app.canvas.zoom());
        let (from, to) = (port(app, from), at(app, to));
        ui.drag(app, from, to);
        ui.release(app, to);
    }

    fn disk(dir: &Path) -> Workflow {
        Workflow::load(dir).unwrap()
    }

    fn selected_edge(app: &App) -> Option<(&str, &str, bool)> {
        app.canvas
            .selected_edge
            .as_ref()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.back))
    }

    #[test]
    fn nodes_are_added_from_the_menu_and_titled_in_place() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let spot = blank(&app);
        menu(&mut ui, &mut app, spot, "新建 AI 步骤");
        assert_eq!(app.canvas.selected_id(), Some("agent"), "{}", app.status);
        assert!(disk(&dir).node("agent").is_ok());
        let zoom = app.canvas.zoom();
        let corner = at(&app, "agent") - design::CARD * zoom * 0.5;
        assert!(corner.distance(spot) < 2., "{corner:?} {spot:?}");

        // The title is ready to type over; Delete there edits the text.
        ui.type_text(&mut app, "新标题");
        ui.key(&mut app, Key::Delete, Modifiers::NONE);
        assert!(app.canvas.positions().contains_key("agent"));
        let away = blank(&app) + vec2(0., 200.);
        ui.click(&mut app, away);
        assert_eq!(disk(&dir).node("agent")?.title, "新标题", "{}", app.status);

        let spot = blank(&app) + vec2(0., 70.);
        menu(&mut ui, &mut app, spot, "新建人工确认");
        assert!(disk(&dir).node("confirm").is_ok(), "{}", app.status);

        // The toolbar offers the same menu.
        let button = ui.find(|text, _| text == "+ 节点");
        ui.click(&mut app, button);
        let entry = ui.find(|text, _| text == "新建 AI 步骤");
        ui.click(&mut app, entry);
        assert!(disk(&dir).node("agent2").is_ok(), "{}", app.status);
        Ok(())
    }

    /// A shared role in the project: `wanted` fills its slot's `required`.
    fn role(repo: &Path, id: &str, required: bool) -> Result<()> {
        let dir = repo.join("roles").join(id);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("role.json"),
            serde_json::to_vec(&serde_json::json!({
                "format": 1, "id": id, "version": "1.0.0", "title": id, "maintainer": "test",
                "summary": "测试", "knowledge": {}, "writes": false, "commands": [],
                "inputs": {"notes": {"about": "要读的材料", "required": required}},
                "gives": {"result": "结论"},
            }))?,
        )?;
        std::fs::write(dir.join("role.md"), "照做。")?;
        Ok(())
    }

    #[test]
    fn every_way_of_adding_a_node_saves_it_complete() -> Result<()> {
        let (repo, dir, _ctx, mut app, mut ui) = window()?;
        let manifest = std::fs::read(dir.join("workflow.json"))?;
        // The workflow's own role has to be there beside the new ones.
        let used = repo.path().join("roles/independent-review");
        std::fs::create_dir_all(&used)?;
        for file in ["role.json", "role.md"] {
            let from = Path::new("roles/independent-review").join(file);
            std::fs::copy(from, used.join(file))?;
        }
        role(repo.path(), "ready", false)?;
        role(repo.path(), "needy", true)?;
        app.rescan()?;
        ui.settle(&mut app);
        let spot = blank(&app);
        ui.right_click(&mut app, spot);
        assert!(!ui.shows("新建命令"), "{:?}", ui.labels());
        let submenu = ui.find(|text, _| text.starts_with("新建共享节点"));
        ui.click(&mut app, submenu);
        assert!(!ui.shows("needy@1.0.0"), "{:?}", ui.labels());
        assert!(!ui.shows("independent-review@1.0.0"), "{:?}", ui.labels());
        let entry = ui.find(|text, _| text.contains("ready@1.0.0"));
        ui.click(&mut app, entry);
        assert!(disk(&dir).node("ready").is_ok(), "{}", app.status);
        // A line into a slot fills it.
        draw_line(&mut ui, &mut app, "plan", "ready");
        assert_eq!(disk(&dir).node("ready")?.reads, ["plan.plan"], "{}", app.status);
        undo(&mut ui, &mut app);
        undo(&mut ui, &mut app);
        assert_eq!(std::fs::read(dir.join("workflow.json"))?, manifest);
        Ok(())
    }

    #[test]
    fn a_title_is_typed_on_its_card() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let title = |dir: &Path| disk(dir).node("plan").unwrap().title.clone();
        let rename = |ui: &mut Probe, app: &mut App, text: &str| {
            let card = at(app, "plan");
            menu(ui, app, card, "改标题");
            ui.type_text(app, text);
        };
        let before = title(&dir);
        rename(&mut ui, &mut app, "不要");
        ui.key(&mut app, Key::Escape, Modifiers::NONE);
        assert_eq!(title(&dir), before, "{}", app.status);
        assert!(app.work.typing.is_none());
        rename(&mut ui, &mut app, "定方案");
        ui.key(&mut app, Key::Enter, Modifiers::NONE);
        assert_eq!(title(&dir), "定方案", "{}", app.status);
        undo(&mut ui, &mut app);
        assert_eq!(title(&dir), before, "{}", app.status);

        // Left open when the window closes or goes to another workflow.
        rename(&mut ui, &mut app, "关窗前");
        ui.close(&mut app);
        assert_eq!(title(&dir), "关窗前");
        ui.settle(&mut app);
        rename(&mut ui, &mut app, "换页前");
        app.load_workflow(dir.clone(), None)?;
        assert_eq!(title(&dir), "换页前");
        Ok(())
    }

    #[test]
    fn lines_are_drawn_from_the_lower_port() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let manifest = std::fs::read(dir.join("workflow.json"))?;

        // While drawn, a refused line says why; Esc gives it up.
        let (from, to) = (port(&app, "check"), at(&app, "plan"));
        ui.drag(&mut app, from, to);
        assert!(ui.shows("已有打回到「implement」"), "{:?}", ui.labels());
        ui.key(&mut app, Key::Escape, Modifiers::NONE);
        ui.release(&mut app, to);
        draw_line(&mut ui, &mut app, "plan", "plan");
        assert!(app.status.contains("不能连到自己"), "{}", app.status);
        draw_line(&mut ui, &mut app, "plan", "approve");
        assert!(app.status.contains("已经连到"), "{}", app.status);
        draw_line(&mut ui, &mut app, "check", "plan");
        assert!(app.status.contains("会成环"), "{}", app.status);
        assert_eq!(std::fs::read(dir.join("workflow.json"))?, manifest);

        draw_line(&mut ui, &mut app, "plan", "check");
        assert!(disk(&dir).node("check")?.reads.contains(&"plan.plan".into()));
        assert_eq!(selected_edge(&app), Some(("plan", "check", false)));
        // Drawn back upstream, it is a return edge.
        draw_line(&mut ui, &mut app, "commit", "implement");
        let back = disk(&dir)
            .node("commit")?
            .on_fail
            .clone()
            .context(app.status.clone())?;
        assert_eq!((back.goto.as_str(), back.max), ("implement", 2));
        assert_eq!(selected_edge(&app), Some(("commit", "implement", true)));
        undo(&mut ui, &mut app);
        undo(&mut ui, &mut app);
        assert_eq!(std::fs::read(dir.join("workflow.json"))?, manifest);
        redo(&mut ui, &mut app);
        assert!(disk(&dir).node("check")?.reads.contains(&"plan.plan".into()));
        Ok(())
    }

    #[test]
    fn menus_and_delete_change_nodes_and_lines_and_undo_takes_each_back() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let original = disk(&dir);
        move_node(&mut app, &mut ui, "review", vec2(-90., 0.));
        let placed = app.canvas.positions();

        // "连线到" from a card's menu, then a click where the line ends.
        let card = at(&app, "plan");
        menu(&mut ui, &mut app, card, "连线到");
        // The panel opened over the lower cards.
        app.canvas.fit();
        ui.settle(&mut app);
        let target = at(&app, "check");
        ui.click(&mut app, target);
        assert_eq!(
            selected_edge(&app),
            Some(("plan", "check", false)),
            "{}",
            app.status
        );
        undo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&original), "{}", app.status);
        app.canvas.selected_edge = None;
        ui.settle(&mut app);

        let card = at(&app, "review");
        menu(&mut ui, &mut app, card, "复制");
        assert_eq!(app.canvas.selected_id(), Some("review2"), "{}", app.status);
        assert_eq!(
            app.canvas.positions()["review2"],
            placed["review"].map(|c| c + 24)
        );
        let copied = disk(&dir);
        undo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&original), "{}", app.status);
        assert!(!dir.join("nodes/review2.md").exists());
        redo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&copied), "{}", app.status);
        undo(&mut ui, &mut app);

        // A node goes with its body, its lines, its return edge and its place,
        // and all of them come back.
        app.canvas.selected = None;
        let card = at(&app, "review");
        menu(&mut ui, &mut app, card, "删除");
        assert!(disk(&dir).node("review").is_err(), "{}", app.status);
        assert!(!dir.join("nodes/review.md").exists());
        assert!(!layout::load(&dir)?.contains_key("review"));
        undo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&original), "{}", app.status);
        assert_eq!(app.canvas.positions(), placed);
        assert_eq!(layout::load(&dir)?["review"], placed["review"]);
        redo(&mut ui, &mut app);
        assert!(disk(&dir).node("review").is_err());
        undo(&mut ui, &mut app);

        // Deleting what others need is refused, and nothing changes.
        app.choose_node("implement", false)?;
        ui.settle(&mut app);
        ui.key(&mut app, Key::Delete, Modifiers::NONE);
        assert!(app.last_error.take().is_some(), "{}", app.status);
        assert!(disk(&dir).same_as(&original));
        assert!(app.canvas.positions().contains_key("implement"));
        ui.settle(&mut app);

        // A line: the other type, then gone.
        app.select_edge("check", "implement", true);
        ui.settle(&mut app);
        ui.key(&mut app, Key::Delete, Modifiers::NONE);
        assert!(disk(&dir).node("check")?.on_fail.is_none(), "{}", app.status);
        undo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&original));
        app.perform(Command::Retype(canvas::SelectedEdge {
            from: "review".into(),
            to: "implement".into(),
            back: true,
        }));
        assert!(disk(&dir).node("review")?.on_fail.is_none(), "{}", app.status);
        assert_eq!(selected_edge(&app), Some(("implement", "review", false)));
        app.perform(Command::Retype(app.canvas.selected_edge.clone().unwrap()));
        assert_eq!(selected_edge(&app), Some(("review", "implement", true)));
        undo(&mut ui, &mut app);
        undo(&mut ui, &mut app);
        assert!(disk(&dir).same_as(&original), "{}", app.status);

        // The arrangement and a move, back and forth with either redo key.
        app.arrange();
        assert!(layout::load(&dir)?.is_empty());
        undo(&mut ui, &mut app);
        assert_eq!(layout::load(&dir)?, placed);
        ui.key(&mut app, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(layout::load(&dir)?.is_empty());
        undo(&mut ui, &mut app);
        undo(&mut ui, &mut app);
        assert_ne!(app.canvas.positions()["review"], placed["review"]);
        redo(&mut ui, &mut app);
        assert_eq!(app.canvas.positions()["review"], placed["review"]);
        Ok(())
    }

    #[test]
    fn a_line_has_its_own_menu() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        draw_line(&mut ui, &mut app, "plan", "check");
        app.canvas.selected_edge = None;
        ui.settle(&mut app);
        let point = app.canvas.point_on("plan", "check");
        menu(&mut ui, &mut app, point, "删除连线");
        assert!(
            !disk(&dir).node("check")?.reads.contains(&"plan.plan".into()),
            "{}",
            app.status
        );
        Ok(())
    }

    #[test]
    fn history_is_kept_per_workflow_and_refused_after_an_outside_change() -> Result<()> {
        let (repo, dir, _ctx, mut app, mut ui) = window()?;
        let other = repo.path().join("workflows/other");
        disk(&dir).save(&other)?;
        app.delete_node("commit");
        assert!(disk(&dir).node("commit").is_err(), "{}", app.status);
        let first = app.work.dir.clone().unwrap();
        app.load_workflow(other.clone(), None)?;
        app.delete_node("review");
        app.load_workflow(first.clone(), None)?;
        ui.settle(&mut app);
        undo(&mut ui, &mut app);
        assert!(disk(&dir).node("commit").is_ok(), "{}", app.status);
        assert!(disk(&other).node("review").is_err());

        app.load_workflow(other.clone(), None)?;
        let mut changed = disk(&other);
        changed.edit_node_full(
            "plan",
            NodeEdit {
                title: Some("别处改的".into()),
                ..Default::default()
            },
        )?;
        changed.save(&other)?;
        ui.settle(&mut app);
        undo(&mut ui, &mut app);
        assert!(app.status.contains("文件已在别处修改"), "{}", app.status);
        assert!(disk(&other).same_as(&changed));
        Ok(())
    }

    #[test]
    fn a_run_and_a_preview_offer_no_changes() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        app.delete_node("commit");
        let now = disk(&dir);
        // As a run shows it: the definition of the moment, not to be changed.
        app.work.run_id = Some(1);
        ui.settle(&mut app);
        let card = at(&app, "plan");
        ui.right_click(&mut app, card);
        assert!(ui.shows("就此节点对话"), "{:?}", ui.labels());
        for entry in ["连线到", "复制", "删除"] {
            assert!(!ui.labels().contains(&entry), "{entry}");
        }
        ui.key(&mut app, Key::Escape, Modifiers::NONE);
        let spot = blank(&app);
        ui.click(&mut app, spot);
        ui.right_click(&mut app, spot);
        assert!(ui.shows("自动排列") && !ui.shows("新建 AI 步骤"));
        ui.click(&mut app, spot + vec2(0., 250.));
        app.canvas.select_id("plan")?;
        ui.key(&mut app, Key::Delete, Modifiers::NONE);
        undo(&mut ui, &mut app);
        assert!(app.status.contains("请切回定义视图"), "{}", app.status);
        let (from, to) = (port(&app, "plan"), at(&app, "check"));
        ui.drag(&mut app, from, to);
        ui.release(&mut app, to);
        assert!(disk(&dir).same_as(&now));

        assert!(disk(&dir).same_as(&now));

        app.work.run_id = None;
        app.work.dir = None;
        app.canvas.select_id("plan")?;
        ui.settle(&mut app);
        ui.key(&mut app, Key::Delete, Modifiers::NONE);
        undo(&mut ui, &mut app);
        let spot = blank(&app);
        ui.right_click(&mut app, spot);
        assert!(!ui.shows("新建 AI 步骤") && !ui.shows("自动排列"));
        assert!(disk(&dir).same_as(&now));
        assert!(app.canvas.positions().contains_key("plan"));
        Ok(())
    }
}
