use super::*;
use egui::{Align2, FontId, Sense, Vec2, pos2};
use weft::flow::Kind;
use weft::flow::layout::{self, Layout};
use weft::view_control::ViewState;
use std::collections::HashSet;

const MIN_ZOOM: f32 = 0.16;
const READABLE_ZOOM: f32 = 0.60;
/// Below this zoom cards offer no port to draw a line from.
const PORT_ZOOM: f32 = 0.5;
const MAX_ZOOM: f32 = 1.90;

use weft::flow::{self, Step, WorkflowView};
use std::collections::HashMap;
const ROW: f32 = 86.;
/// Between the columns of the automatic arrangement.
const COLUMN: f32 = CARD.x + 52.;
/// Kept right of the graph for what a return edge says.
const RETURN_LABEL: f32 = 70.;
/// Kept left of the graph for where a loop over a list stands.
const NEXT_LABEL: f32 = 130.;
/// How much of an item's text a line shows.
const ITEM_TEXT: usize = 8;

struct Drag {
    id: String,
    /// From the card's origin to where it was picked up, on the canvas.
    grab: Vec2,
    start: Pos2,
}

struct Link {
    from: usize,
    to: usize,
}

struct ReturnLink {
    from: usize,
    to: usize,
    used: u64,
    max: u64,
}

/// From the node that ends a loop over a list back to where it starts.
struct NextLink {
    from: usize,
    to: usize,
    label: String,
    /// The cards of the loop's steps.
    body: Vec<usize>,
    /// Which item a run is on, such as `第 2/3 项`.
    item: Option<String>,
}

struct Card {
    id: String,
    title: String,
    kind: Kind,
    status: String,
    caption: String,
    activity: String,
    /// How the node differs from the plan's version before, if it does.
    mark: &'static str,
    /// Set on a card a loop comes back to and on every step of a loop over a
    /// list: how far it has got, empty if there is nothing to say.
    cycle: Option<String>,
    origin: Pos2,
}

impl Card {
    fn rect(&self) -> Rect {
        Rect::from_min_size(self.origin, CARD)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectedEdge {
    pub from: String,
    pub to: String,
    pub back: bool,
}

/// What can be done with what the canvas shows.
#[derive(Default, Clone)]
pub(super) struct Offers {
    /// The definition can be changed.
    pub edit: bool,
    /// Cards can be arranged, and nodes talked about.
    pub workflow: bool,
    /// The nodes of the run on show that can be run again.
    pub rerun: HashSet<String>,
    /// Shared roles as `<id>@<version>` and title.
    pub roles: Vec<(String, String)>,
}

#[derive(Clone)]
enum MenuTarget {
    /// A point of the canvas with nothing on it.
    Blank(Pos2),
    Edge(SelectedEdge),
}

pub(super) struct Canvas {
    cards: Vec<Card>,
    links: Vec<Link>,
    returns: Vec<ReturnLink>,
    nexts: Vec<NextLink>,
    glide: Option<(usize, f64, Vec2, f32)>,
    clicked: bool,
    pub(super) selected: Option<usize>,
    pub(super) selected_edge: Option<SelectedEdge>,
    /// The node "连线到" draws a line from, until a target is clicked.
    pub(super) connect_from: Option<String>,
    /// The node whose lower port a line is being dragged from.
    wiring: Option<String>,
    /// Why the line being drawn may not go to these nodes.
    pub(super) refusals: HashMap<String, String>,
    /// What the menus offer, set by the window.
    pub(super) offers: Offers,
    /// What a menu or a drag has just asked for, for the window to do.
    pub(super) command: Option<edit::Command>,
    /// What the context menu of the background is about.
    menu: Option<MenuTarget>,
    viewport: Option<Rect>,
    /// The node the conversation on show is about.
    pub(super) talking: Option<String>,
    drag: Option<Drag>,
    /// The node a drag has just set down and where it came from, for the window
    /// to remember.
    pub(super) dropped: Option<(String, [i32; 2])>,
    pan: Vec2,
    zoom: f32,
    target: Option<usize>,
    focus_target: Option<usize>,
    fit: bool,
    initial_view: bool,
    zoom_button: Option<f32>,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            cards: Vec::new(),
            links: Vec::new(),
            returns: Vec::new(),
            nexts: Vec::new(),
            glide: None,
            clicked: false,
            selected: None,
            selected_edge: None,
            connect_from: None,
            wiring: None,
            refusals: HashMap::new(),
            offers: Offers::default(),
            command: None,
            menu: None,
            viewport: None,
            talking: None,
            drag: None,
            dropped: None,
            pan: Vec2::ZERO,
            zoom: 1.,
            target: None,
            focus_target: None,
            fit: false,
            initial_view: true,
            zoom_button: None,
        }
    }
}

impl Canvas {
    pub(super) fn from_view(view: &WorkflowView) -> Self {
        let mut canvas = Self::default();
        let workflow = &view.workflow;
        let mut positions = HashMap::new();
        let mut layers = Vec::<Vec<usize>>::new();
        let mut indices = HashMap::new();
        for node in workflow.order() {
            let layer = workflow
                .sources(node)
                .iter()
                .map(|id| positions[id] + 1)
                .max()
                .unwrap_or(0);
            positions.insert(node.id.as_str(), layer);
            if layer == layers.len() {
                layers.push(Vec::new());
            }
            let i = canvas.cards.len();
            layers[layer].push(i);
            indices.insert(node.id.as_str(), i);
            let caption = match node.kind {
                Kind::Agent => workflow
                    .agent(node)
                    .map(|a| {
                        a.model
                            .split_once('/')
                            .map_or(&*a.model, |(_, id)| id)
                            .to_owned()
                    })
                    .unwrap_or_default(),
                Kind::Command => node.run.join(" · "),
                Kind::Human => kind_name(node.kind).into(),
            };
            canvas.cards.push(Card {
                id: node.id.clone(),
                title: node.title.clone(),
                kind: node.kind,
                caption,
                activity: String::new(),
                mark: "",
                cycle: None,
                status: "未运行".into(),
                origin: Pos2::ZERO,
            });
        }
        // Cards with a recorded position first, so that the others, arranged
        // by layer, can keep out of their way.
        let mut taken = Vec::new();
        for card in &mut canvas.cards {
            if let Some(&[x, y]) = view.layout.get(&card.id) {
                card.origin = pos2(x as f32, y as f32);
                taken.push(card.rect());
            }
        }
        for (row, layer) in layers.iter().enumerate() {
            for (column, &index) in layer.iter().enumerate() {
                let card = &mut canvas.cards[index];
                if view.layout.contains_key(&card.id) {
                    continue;
                }
                let x = (column as f32 - (layer.len() - 1) as f32 / 2.) * COLUMN;
                card.origin = clear_of(pos2(x, row as f32 * ROW), &taken);
                taken.push(card.rect());
            }
        }
        for edge in &view.edges {
            let (from, to) = (indices[edge.from.as_str()], indices[edge.to.as_str()]);
            if edge.back {
                let max = workflow
                    .node(&edge.from)
                    .unwrap()
                    .on_fail
                    .as_ref()
                    .unwrap()
                    .max;
                canvas.returns.push(ReturnLink {
                    from,
                    to,
                    used: 0,
                    max,
                });
            } else {
                canvas.links.push(Link { from, to });
            }
        }
        for node in &workflow.nodes {
            if let Some(each) = &node.each
                && let (Some(&from), Some(&to)) =
                    (indices.get(node.id.as_str()), indices.get(each.goto.as_str()))
            {
                let body: Vec<_> = workflow
                    .loop_body(node)
                    .into_iter()
                    .filter_map(|id| indices.get(id).copied())
                    .collect();
                canvas.nexts.push(NextLink {
                    from,
                    to,
                    label: "逐项".into(),
                    body,
                    item: None,
                });
            }
        }
        canvas.mark_cycles(&[]);
        canvas.fit = true;
        canvas
    }

    /// Marks the nodes that are new (true) or changed (false).
    pub(super) fn mark(&mut self, changed: &std::collections::BTreeMap<String, bool>) {
        for card in &mut self.cards {
            card.mark = match changed.get(&card.id) {
                Some(true) => "新增",
                Some(false) => "改动",
                None => "",
            };
        }
    }

    /// Cards of an earlier version say nothing about how the run stands.
    pub(super) fn historic(&mut self) {
        for card in &mut self.cards {
            card.status.clear();
        }
    }

    pub(super) fn update_steps(&mut self, view: &WorkflowView, steps: &[Step]) {
        for card in &mut self.cards {
            let last = steps
                .iter()
                .rev()
                .find(|s| !s.superseded && s.node == card.id);
            card.status = last.map_or("未运行", |s| s.status.as_str()).into();
            card.activity = last.map_or_else(String::new, |s| s.activity.clone());
        }
        for edge in &mut self.returns {
            if let Ok(node) = view.workflow.node(&self.cards[edge.from].id)
                && let Some((used, max)) = flow::loops(node, steps)
            {
                edge.used = used;
                edge.max = max;
            }
        }
        for edge in &mut self.nexts {
            let end = &self.cards[edge.from].id;
            let item = steps
                .iter()
                .rev()
                .filter(|s| !s.superseded)
                .find_map(|s| s.item.as_ref().filter(|item| item.each == *end));
            edge.item = item.map(|item| item.place());
            edge.label = item.map_or_else(
                || "逐项".into(),
                |item| {
                    let mut text: String = item.text.chars().take(ITEM_TEXT).collect();
                    if text.len() < item.text.len() {
                        text.push('…');
                    }
                    format!("{} · {text}", item.place())
                },
            );
        }
        self.mark_cycles(steps);
    }

    /// Says on each card which loops it starts or is part of. With a run's
    /// steps, how far they have got: several return lines on one card have no
    /// one number, so theirs stay on the lines.
    fn mark_cycles(&mut self, steps: &[Step]) {
        for (i, card) in self.cards.iter_mut().enumerate() {
            let mut returns = self.returns.iter().filter(|r| r.to == i);
            let (first, more) = (returns.next(), returns.next().is_some());
            let each = self.nexts.iter().find(|n| n.body.contains(&i));
            card.cycle = (first.is_some() || each.is_some()).then(|| {
                let count = first
                    .filter(|_| !more && !steps.is_empty())
                    .map(|r| format!("{}/{}", r.used, r.max));
                let item = each.and_then(|each| each.item.clone());
                [item, count].into_iter().flatten().collect::<Vec<_>>().join(" · ")
            });
        }
    }

    /// Where on screen a node's title is written, if it is on show.
    pub(super) fn title_rect(&self, id: &str) -> Option<Rect> {
        let card = self.cards.iter().find(|c| c.id == id)?;
        let viewport = self.viewport?;
        let r = self.screen_rect(viewport.min, card.rect());
        let title = Rect::from_min_size(
            pos2(r.left() + 24. * self.zoom, r.top() + 17. * self.zoom - 11.),
            vec2((r.width() - 30. * self.zoom).max(120.), 22.),
        );
        viewport.intersects(title).then_some(title)
    }

    pub(super) fn selected_id(&self) -> Option<&str> {
        self.selected
            .and_then(|i| self.cards.get(i))
            .map(|c| c.id.as_str())
    }

    pub(super) fn select_id(&mut self, id: &str) -> Result<()> {
        let i = self
            .cards
            .iter()
            .position(|n| n.id == id)
            .ok_or_else(|| anyhow::anyhow!("找不到节点 {id}"))?;
        self.selected = Some(i);
        self.reveal(i);
        Ok(())
    }

    pub(super) fn keep_view(&mut self, old: &Self) {
        if let Some(id) = old.selected_id() {
            let _ = self.select_id(id);
        }
        // A rebuild does not interrupt a drag.
        if let Some(drag) = &old.drag
            && let Some(dragged) = old.cards.iter().find(|c| c.id == drag.id)
            && let Some(card) = self.cards.iter_mut().find(|c| c.id == drag.id)
        {
            card.origin = dragged.origin;
            self.drag = Some(Drag {
                id: drag.id.clone(),
                grab: drag.grab,
                start: drag.start,
            });
        }
        self.wiring = old.wiring.clone();
        self.menu = old.menu.clone();
        self.offers = old.offers.clone();
        self.pan = old.pan;
        self.zoom = old.zoom;
        self.fit = false;
        self.initial_view = false;
    }

    /// Everything an overview has to show: the cards, the lines and the room
    /// for the labels of return edges.
    fn bounds(&self) -> Rect {
        let mut r = self
            .cards
            .iter()
            .fold(Rect::NOTHING, |r, c| r.union(c.rect()));
        for point in self.routes().iter().flat_map(|route| &route.points) {
            r.extend_with(*point);
        }
        if !self.returns.is_empty() {
            r.max.x += RETURN_LABEL;
        }
        if !self.nexts.is_empty() {
            r.min.x -= NEXT_LABEL;
        }
        r
    }

    pub(super) fn fit(&mut self) {
        self.glide = None;
        self.target = None;
        self.fit = true;
    }

    pub(super) fn view_state(&self) -> ViewState {
        ViewState {
            page: "workspace".into(),
            node_id: self.selected_id().map(str::to_owned),
            nodes: self.cards.iter().map(|n| n.id.clone()).collect(),
            zoom: self.zoom,
            pan: self.pan.into(),
            ..Default::default()
        }
    }

    pub(super) fn focus_selected(&mut self) {
        if let Some(index) = self.selected {
            self.smooth_focus(index);
        }
    }

    pub(super) fn focus_id(&mut self, id: &str) -> Result<()> {
        let Some(index) = self.cards.iter().position(|card| card.id == id) else {
            anyhow::bail!("找不到节点 {id}");
        };
        self.selected = Some(index);
        self.focus(index);
        Ok(())
    }

    fn reveal(&mut self, id: usize) {
        self.target = Some(id);
    }

    fn smooth_focus(&mut self, index: usize) {
        self.glide = Some((index, -1., self.pan, self.zoom));
    }

    fn focus(&mut self, id: usize) {
        self.glide = None;
        self.focus_target = Some(id);
    }

    fn zoom_at(&mut self, point: Vec2, multiple: f32) {
        self.glide = None;
        let old = self.zoom;
        self.zoom = (old * multiple).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = point - (point - self.pan) * (self.zoom / old);
    }

    /// Card indices in the order they are painted and claim the pointer: the
    /// selected one above the rest, the one being dragged above all.
    fn stacking(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.cards.len()).collect();
        let dragged = self.drag.as_ref().map(|d| d.id.as_str());
        order.sort_by_key(|&i| {
            (
                dragged == Some(self.cards[i].id.as_str()),
                self.selected == Some(i),
            )
        });
        order
    }

    /// The lines to draw: every dependency, then every return edge, then every
    /// line on to a next item.
    fn wires(&self) -> Vec<route::Wire> {
        let links = self.links.iter().map(|l| route::Wire {
            from: l.from,
            to: l.to,
            back: false,
            next: false,
        });
        let returns = self.returns.iter().map(|r| route::Wire {
            from: r.from,
            to: r.to,
            back: true,
            next: false,
        });
        let nexts = self.nexts.iter().map(|n| route::Wire {
            from: n.from,
            to: n.to,
            back: false,
            next: true,
        });
        links.chain(returns).chain(nexts).collect()
    }

    fn routes(&self) -> Vec<route::Route> {
        let cards: Vec<_> = self.cards.iter().map(Card::rect).collect();
        route::routes(&cards, &self.wires())
    }

    /// Moves the dragged card with the pointer, and ends the drag once the
    /// button is up.
    fn drag_cards(&mut self, ui: &egui::Ui, viewport: Rect) {
        let Some(drag) = &self.drag else {
            return;
        };
        let Some(card) = self.cards.iter_mut().find(|c| c.id == drag.id) else {
            self.drag = None;
            return;
        };
        let (pointer, down) =
            ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
        if let Some(pointer) = pointer {
            let world = (pointer - viewport.min - self.pan) / self.zoom;
            let (at, limit) = (world - drag.grab, layout::LIMIT as f32);
            card.origin = pos2(at.x.clamp(-limit, limit), at.y.clamp(-limit, limit));
        }
        if down {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else {
            card.origin = card.origin.round();
            if card.origin != drag.start {
                let start = [drag.start.x as i32, drag.start.y as i32];
                self.dropped = Some((drag.id.clone(), start));
            }
            self.drag = None;
        }
    }

    /// Puts a card being dragged back where it was, or gives up a line being
    /// drawn from a port.
    pub(super) fn cancel_drag(&mut self) -> bool {
        if self.wiring.take().is_some() {
            return true;
        }
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if let Some(card) = self.cards.iter_mut().find(|c| c.id == drag.id) {
            card.origin = drag.start;
        }
        true
    }

    /// The node a line is being drawn from, by either means.
    pub(super) fn drawing_from(&self) -> Option<&str> {
        self.wiring.as_deref().or(self.connect_from.as_deref())
    }

    /// Where a new node goes: where asked for, else clear of the others near
    /// the middle of the view.
    pub(super) fn room_for(&self, at: Option<Pos2>) -> [i32; 2] {
        let at = at.unwrap_or_else(|| {
            let middle = self.viewport.map_or(Vec2::ZERO, |v| v.size() * 0.5);
            let mut card = Rect::from_min_size(
                ((middle - self.pan) / self.zoom - CARD * 0.5).to_pos2(),
                CARD,
            );
            while self.cards.iter().any(|c| c.rect().intersects(card.expand(8.))) {
                card = card.translate(vec2(COLUMN, 0.));
            }
            card.min
        });
        let limit = layout::LIMIT as f32;
        [at.x, at.y].map(|c| c.round().clamp(-limit, limit) as i32)
    }

    /// The entries of the menu for empty canvas, which the toolbar shows too.
    pub(super) fn add_menu(&mut self, ui: &mut egui::Ui, at: Option<Pos2>) {
        let mut pick = None;
        if self.offers.edit {
            for (label, kind) in [
                ("新建 AI 步骤", Kind::Agent),
                ("新建人工确认", Kind::Human),
            ] {
                if ui.button(label).clicked() {
                    pick = Some(edit::NewNode::Kind(kind));
                }
            }
            if !self.offers.roles.is_empty() {
                ui.menu_button("新建共享节点", |ui| {
                    for (spec, title) in &self.offers.roles {
                        if ui.button(format!("{title} · {spec}")).clicked() {
                            pick = Some(edit::NewNode::Shared(spec.clone()));
                            ui.close_menu();
                        }
                    }
                });
            }
            ui.separator();
        }
        if let Some(new) = pick {
            self.command = Some(edit::Command::Add(new, at));
            ui.close_menu();
        }
        if ui.button("自动排列").clicked() {
            self.command = Some(edit::Command::Arrange);
            ui.close_menu();
        }
    }

    fn node_menu(&mut self, ui: &mut egui::Ui, id: &str) {
        use edit::Command;
        let mut pick = None;
        let mut entry = |ui: &mut egui::Ui, label: &str, command: Command| {
            if ui.button(label).clicked() {
                pick = Some(command);
            }
        };
        if self.offers.workflow {
            entry(ui, "就此节点对话", Command::Talk(id.into()));
        }
        if self.offers.edit {
            entry(ui, "改标题", Command::Rename(id.into()));
            entry(ui, "连线到", Command::ConnectFrom(id.into()));
            entry(ui, "复制", Command::Copy(id.into()));
            entry(ui, "删除", Command::Delete(id.into()));
        }
        if self.offers.rerun.contains(id) {
            entry(ui, "从此节点重跑", Command::Rerun(id.into()));
        }
        if pick.is_some() {
            self.command = pick;
            ui.close_menu();
        }
    }

    fn background_menu(&mut self, ui: &mut egui::Ui) {
        match self.menu.clone() {
            Some(MenuTarget::Blank(at)) if self.offers.workflow => self.add_menu(ui, Some(at)),
            Some(MenuTarget::Edge(edge)) if self.offers.edit => {
                let retype = if edge.back {
                    "改类型：改为传递线"
                } else {
                    "改类型：改为打回线"
                };
                if ui.button("删除连线").clicked() {
                    self.command = Some(edit::Command::DeleteEdge(edge.clone()));
                    ui.close_menu();
                }
                if ui.button(retype).clicked() {
                    self.command = Some(edit::Command::Retype(edge));
                    ui.close_menu();
                }
            }
            _ => {
                ui.close_menu();
            }
        }
    }

    /// Where every card stands, in the form layout.json keeps.
    pub(super) fn positions(&self) -> Layout {
        self.cards
            .iter()
            .map(|c| {
                let at = c.origin.round();
                (c.id.clone(), [at.x as i32, at.y as i32])
            })
            .collect()
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        self.clicked = false;
        let selected = self.selected;
        let (viewport, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        // A fixed ID: its menu stays open while the panel around it changes.
        let bg = ui.interact(
            viewport,
            egui::Id::new("graph_background"),
            Sense::click_and_drag(),
        );
        if let Some(previous) = self.viewport
            && previous != viewport
        {
            // The same point stays in the middle as the panel changes size.
            self.pan += (viewport.size() - previous.size()) * 0.5;
            if self.target.is_none() {
                self.target = selected;
            }
        }
        self.viewport = Some(viewport);
        let paint = ui.painter_at(viewport);
        let t = theme(ui.ctx());
        // The view holds still under a card being dragged.
        if self.drag.is_some() {
            self.target = None;
            self.focus_target = None;
            self.glide = None;
        }

        let available = viewport.shrink(20.);
        let bounds = self.bounds();
        if std::mem::take(&mut self.initial_view) && !self.cards.is_empty() {
            let world_view = Rect::from_min_size(Pos2::ZERO, viewport.size()).shrink(20.);
            if !world_view.contains_rect(bounds) {
                let scale = (available.size() / bounds.size()).min_elem();
                if scale >= READABLE_ZOOM {
                    self.fit_to(viewport, bounds, scale);
                    ui.ctx().request_repaint();
                } else {
                    self.reveal(0);
                }
            }
        }
        if std::mem::take(&mut self.fit) {
            if self.cards.is_empty() {
                self.pan = Vec2::ZERO;
                self.zoom = 1.;
            }
            if bounds.is_finite() {
                let scale = (available.size() / bounds.size()).min_elem();
                self.fit_to(viewport, bounds, scale);
                ui.ctx().request_repaint();
            }
        }
        if let Some(factor) = self.zoom_button.take() {
            self.zoom_at(viewport.size() * 0.5, factor);
            ui.ctx().request_repaint();
        }
        if let Some(target) = self.focus_target.take().and_then(|i| self.cards.get(i)) {
            self.zoom = 1.;
            self.pan = viewport.size() * 0.5 - target.rect().center().to_vec2();
            ui.ctx().request_repaint();
        }
        if let Some(target) = self.target.take().and_then(|i| self.cards.get(i)) {
            let card = self.screen_rect(viewport.min, target.rect());
            // A reveal keeps the current zoom and only pans by the distance
            // needed to bring an offscreen card into the viewport.
            for axis in 0..2 {
                self.pan[axis] += if card.size()[axis] > available.size()[axis] {
                    available.center()[axis] - card.center()[axis]
                } else {
                    (available.min[axis] - card.min[axis]).max(0.0)
                        + (available.max[axis] - card.max[axis]).min(0.0)
                };
            }
        }
        if let Some((i, start, pan, zoom)) = self.glide {
            let now = ui.input(|i| i.time);
            let start = if start < 0. { now } else { start };
            let f = 1. - (1. - ((now - start) / 0.18).clamp(0., 1.) as f32).powi(3);
            let dest = viewport.size() * 0.5 - self.cards[i].rect().center().to_vec2();
            self.pan = pan + (dest - pan) * f;
            self.zoom = zoom + (1. - zoom) * f;
            self.glide = (f < 1.).then_some((i, start, pan, zoom));
            ui.ctx().request_repaint();
        }
        if bg.dragged() {
            self.glide = None;
            self.pan += ui.input(|i| i.pointer.delta());
        }
        // Background hover alone excludes cards. Zoom follows the pointer
        // anywhere in the graph while respecting overlapping windows.
        if ui.rect_contains_pointer(viewport) {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                let point = ui
                    .input(|i| i.pointer.hover_pos())
                    .unwrap_or(viewport.center());
                self.zoom_at(point - viewport.min, (scroll * 0.003).exp());
                ui.ctx().request_repaint();
            }
        }

        if self.cards.is_empty() {
            paint.text(
                viewport.min + vec2(32., 56.),
                Align2::LEFT_TOP,
                "用对话设计工作流",
                FontId::proportional(15.),
                t.fg,
            );
            return;
        }

        // Cards take the pointer before anything is painted, so that this
        // frame shows where a dragged one now is.
        let mut focus = None;
        let mut cards = Vec::new();
        for i in self.stacking() {
            let id = self.cards[i].id.clone();
            let dragged = self.drag.as_ref().is_some_and(|d| d.id == id);
            let r = self.screen_rect(viewport.min, self.cards[i].rect());
            if !dragged && !viewport.intersects(r) {
                continue;
            }
            let card = ui.interact(
                r.intersect(viewport),
                ui.id().with(("graph_node", &id)),
                Sense::click_and_drag(),
            );
            if card.drag_started_by(egui::PointerButton::Primary)
                && let Some(press) = ui.input(|i| i.pointer.press_origin())
            {
                let origin = self.cards[i].origin;
                let world = (press - viewport.min - self.pan) / self.zoom;
                self.glide = None;
                self.drag = Some(Drag {
                    id: id.clone(),
                    grab: world - origin.to_vec2(),
                    start: origin,
                });
            } else if card.dragged()
                && !card.dragged_by(egui::PointerButton::Primary)
            {
                self.glide = None;
                self.pan += ui.input(|i| i.pointer.delta());
            }
            if card.clicked() {
                if let Some(from) = self.connect_from.take() {
                    self.command = Some(edit::Command::Link(from, id.clone()));
                } else {
                    self.choose(i);
                }
            }
            if card.secondary_clicked() {
                self.choose(i);
            }
            if self.offers.workflow {
                card.context_menu(|ui| self.node_menu(ui, &id));
            }
            if card.double_clicked()
                || (card.has_focus()
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F)))
            {
                focus = Some(i);
                ui.ctx().request_repaint();
            }
            cards.push((i, card));
        }
        self.drag_cards(ui, viewport);

        // The lower port takes the pointer over its card.
        let mut open_ports = Vec::new();
        if self.offers.edit && self.zoom >= PORT_ZOOM {
            let reach = (6. * self.zoom).max(8.);
            for (i, card) in &cards {
                let id = self.cards[*i].id.clone();
                let at = self
                    .screen_rect(viewport.min, self.cards[*i].rect())
                    .center_bottom();
                let port = ui.interact(
                    Rect::from_center_size(at, Vec2::splat(reach * 2.)).intersect(viewport),
                    ui.id().with(("graph_port", &id)),
                    Sense::click_and_drag(),
                );
                if port.drag_started_by(egui::PointerButton::Primary) {
                    self.glide = None;
                    self.connect_from = None;
                    self.wiring = Some(id);
                } else if port.clicked() {
                    self.choose(*i);
                }
                if port.hovered() || card.hovered() || self.selected == Some(*i) {
                    open_ports.push(*i);
                }
            }
        }
        // The card a line being drawn is over.
        let pointer = ui.input(|i| i.pointer.latest_pos());
        let from = self
            .drawing_from()
            .and_then(|id| self.cards.iter().position(|c| c.id == id));
        let over = from.and_then(|_| {
            let pointer = pointer.filter(|p| viewport.contains(*p))?;
            self.stacking().into_iter().rev().find(|&i| {
                self.screen_rect(viewport.min, self.cards[i].rect())
                    .contains(pointer)
            })
        });
        if self.wiring.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            if let (Some(from), Some(to)) = (self.wiring.take(), over) {
                let to = self.cards[to].id.clone();
                self.command = Some(edit::Command::Link(from, to));
            }
        }

        let z = self.zoom;
        let screen: Vec<_> = self
            .cards
            .iter()
            .map(|card| self.screen_rect(viewport.min, card.rect()))
            .collect();
        let path = selected.map(|i| self.focus_path(i));
        let dim = |i| path.as_ref().is_some_and(|set| !set.contains(&i));
        let faded = |dimmed: bool| {
            let mut p = paint.clone();
            if dimmed {
                p.multiply_opacity(0.85);
            }
            p
        };

        let mut ports = Vec::new();
        let mut lines = Vec::new();
        let mut labels = Vec::new();
        for (index, (wire, route)) in self.wires().into_iter().zip(self.routes()).enumerate() {
            let edge = SelectedEdge {
                from: self.cards[wire.from].id.clone(),
                to: self.cards[wire.to].id.clone(),
                back: wire.back,
            };
            let picked = self.selected_edge.as_ref() == Some(&edge);
            let dimmed = !picked && (dim(wire.from) || dim(wire.to));
            let touched = selected.is_some_and(|i| i == wire.from || i == wire.to);
            // A chosen line stands alone; a chosen node, with the lines on it.
            let lit = picked || (self.selected_edge.is_none() && touched);
            let color = if lit {
                t.accent
            } else if wire.back {
                t.wire
            } else if wire.next {
                t.run
            } else {
                t.branch
            };
            let points: Vec<_> = route
                .points
                .iter()
                .map(|p| viewport.min + self.pan + p.to_vec2() * z)
                .collect();
            // Only a return line says anything: how often it has been taken.
            // What a line carries is shown by clicking it.
            if wire.back && z >= 0.47 {
                let back = &self.returns[index - self.links.len()];
                let tint = if picked {
                    t.accent
                } else if back.used > 0 {
                    t.run
                } else {
                    t.fg2
                };
                let galley = paint.layout_no_wrap(
                    format!("打回 {}/{}", back.used, back.max),
                    FontId::proportional((11. * z).clamp(10., 14.)),
                    tint,
                );
                labels.push((galley, points.clone(), dimmed, tint));
            }
            if wire.next && z >= 0.47 {
                let next = &self.nexts[index - self.links.len() - self.returns.len()];
                let galley = paint.layout_no_wrap(
                    next.label.clone(),
                    FontId::proportional((11. * z).clamp(10., 14.)),
                    t.run,
                );
                labels.push((galley, points.clone(), dimmed, t.run));
            }
            if !wire.back && !wire.next {
                ports.push((wire.from, points[0], dimmed, color, lit));
                ports.push((wire.to, points[points.len() - 1], dimmed, color, lit));
            }
            // A line to a next item only shows: it cannot be chosen.
            let edge = (!wire.next).then_some(edge);
            lines.push((lit, picked, edge, points, color, dimmed, (wire.back, wire.next)));
        }

        // Lines go under the cards, the highlighted ones over the others.
        lines.sort_by_key(|line| line.0);
        ports.sort_by_key(|port| port.4);
        for (_, picked, _, points, color, dimmed, (back, next)) in &lines {
            let p = faded(*dimmed);
            let width = if *picked { z * 1.7 } else { z };
            let base = if *back { 1.35 } else { 1.5 };
            let stroke = Stroke::new((base * width).max(1.), *color);
            if *back || *next {
                // Long dashes for the next item, short ones for a return.
                let dash = if *next { 10. } else { 4. };
                p.extend(egui::Shape::dashed_line(points, stroke, dash * z, 4. * z));
                let tip = points[points.len() - 1];
                let foot = tip - vec2(0., 8.) * z;
                let wing = vec2(4., 0.) * z;
                p.add(egui::Shape::convex_polygon(
                    vec![tip, foot + wing, foot - wing],
                    *color,
                    Stroke::NONE,
                ));
            } else {
                p.add(egui::Shape::line(points.clone(), stroke));
            }
        }
        // A label takes the first spot along its line clear of cards, other
        // labels and, if it can, other lines. With none, it goes under the cards.
        let mut placed: Vec<Rect> = Vec::new();
        let mut above = Vec::new();
        for (galley, points, dimmed, tint) in labels {
            let size = galley.size();
            let spots: Vec<Rect> = [0.5, 0.4, 0.6, 0.3, 0.7, 0.2, 0.8]
                .into_iter()
                .flat_map(|fraction| {
                    let at = route::along(&points, fraction);
                    [1., -1.].map(|side: f32| {
                        let x = if side > 0. { at.x + 6. } else { at.x - 6. - size.x };
                        Rect::from_min_size(pos2(x, at.y - size.y * 0.5), size)
                    })
                })
                .collect();
            let apart = |spot: &Rect| {
                !screen.iter().any(|card| card.expand(1.).intersects(*spot))
                    && !placed.iter().any(|other| other.intersects(*spot))
            };
            let uncrossed = |spot: &Rect| {
                !lines.iter().any(|line| {
                    line.3
                        .windows(2)
                        .any(|s| spot.intersects(Rect::from_two_pos(s[0], s[1])))
                })
            };
            let spot = spots
                .iter()
                .find(|s| apart(s) && uncrossed(s))
                .or_else(|| spots.iter().find(|s| apart(s)));
            match spot {
                Some(&spot) => {
                    placed.push(spot);
                    above.push((spot, galley, dimmed, tint));
                }
                None => faded(dimmed).galley(spots[0].min, galley, tint),
            }
        }

        for (i, response) in &cards {
            let (i, r) = (*i, screen[*i]);
            let node = &self.cards[i];
            let talking = self.talking.as_deref() == Some(node.id.as_str());
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    selected == Some(i),
                    format!(
                        "{} · {} · {}{}{}",
                        kind_name(node.kind),
                        node.title,
                        node.status,
                        node.cycle.as_deref().map_or_else(String::new, |progress| {
                            format!(" · 循环 {progress}").trim_end().to_owned()
                        }),
                        if talking { " · 正在讨论" } else { "" }
                    ),
                )
            });
            draw_card(
                &faded(dim(i)),
                r,
                node,
                t,
                z,
                selected == Some(i) || from == Some(i),
                response.hovered(),
                talking,
            );
            focus_ring(ui, response);
            // Painted with their card, so a card above covers them too.
            for &(_, at, dimmed, color, _) in ports.iter().filter(|p| p.0 == i) {
                port(&faded(dimmed), at, t, color, z);
            }
            if open_ports.contains(&i) {
                port(&paint, r.center_bottom(), t, t.accent, z);
            }
        }
        for (spot, galley, dimmed, tint) in above {
            let p = faded(dimmed);
            p.rect_filled(spot.expand2(vec2(2., 0.)), 2, t.well);
            p.galley(spot.min, galley, tint);
        }

        // The line being drawn, over everything, with why it cannot end here.
        if let (Some(from), Some(cursor)) = (from, pointer) {
            let target = over.filter(|&i| i != from);
            let refusal = over.and_then(|i| self.refusals.get(&self.cards[i].id));
            let color = if refusal.is_some() { t.fail } else { t.accent };
            paint.extend(egui::Shape::dashed_line(
                &[screen[from].center_bottom(), cursor],
                Stroke::new((1.8 * z).max(1.5), color),
                5. * z,
                4. * z,
            ));
            if let Some(i) = target {
                paint.rect_stroke(
                    screen[i].expand(2.),
                    (5. * z).round() as u8,
                    Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Outside,
                );
            }
            if let Some(reason) = refusal {
                let width = (viewport.width() - 24.).min(320.);
                let galley = paint.layout(reason.clone(), FontId::proportional(12.), color, width);
                let size = galley.size();
                let at = pos2(
                    (cursor.x + 12.).min(viewport.right() - size.x - 8.),
                    (cursor.y + 14.).min(viewport.bottom() - size.y - 8.),
                );
                paint.rect_filled(Rect::from_min_size(at, size).expand(4.), 3, t.popup);
                paint.galley(at, galley, color);
            }
        }

        let hit = |pos: Pos2| {
            lines
                .iter()
                .filter_map(|line| Some((route::distance(pos, &line.3), line.2.as_ref()?)))
                .filter(|(distance, _)| *distance < 8.)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, edge)| edge.clone())
        };
        if bg.clicked() {
            self.connect_from = None;
            self.selected_edge = bg.interact_pointer_pos().and_then(hit);
            self.selected = None;
        }
        if bg.secondary_clicked()
            && let Some(pos) = bg.interact_pointer_pos()
        {
            self.menu = Some(match hit(pos) {
                Some(edge) => {
                    self.selected = None;
                    self.selected_edge = Some(edge.clone());
                    MenuTarget::Edge(edge)
                }
                None => MenuTarget::Blank(((pos - viewport.min - self.pan) / z).to_pos2()),
            });
        }
        bg.context_menu(|ui| self.background_menu(ui));
        if let Some(i) = focus {
            self.smooth_focus(i);
        }
        for (i, response) in cards {
            let node = &self.cards[i];
            response.on_hover_text(format!(
                "{}\n{}\n{}\n拖动摆放 · 双击聚焦 · F 回到可读大小",
                kind_name(node.kind),
                node.title,
                format!("{} · {} {}", node.status, node.caption, node.activity)
            ));
        }
    }

    fn choose(&mut self, i: usize) {
        self.clicked = true;
        self.selected = Some(i);
        self.selected_edge = None;
    }

    fn focus_path(&self, selected: usize) -> HashSet<usize> {
        let mut path = HashSet::new();
        for reverse in [false, true] {
            let mut seen = HashSet::new();
            let mut pending = vec![selected];
            while let Some(i) = pending.pop() {
                if seen.insert(i) {
                    for link in &self.links {
                        let (from, to) = if reverse {
                            (link.to, link.from)
                        } else {
                            (link.from, link.to)
                        };
                        if from == i {
                            pending.push(to);
                        }
                    }
                }
            }
            path.extend(seen);
        }
        path
    }

    fn screen_rect(&self, origin: Pos2, world: Rect) -> Rect {
        Rect::from_min_size(
            origin + self.pan + world.min.to_vec2() * self.zoom,
            world.size() * self.zoom,
        )
    }

    fn fit_to(&mut self, viewport: Rect, bounds: Rect, scale: f32) {
        self.zoom = scale.clamp(MIN_ZOOM, 1.);
        self.pan = viewport.size() * 0.5 - bounds.center().to_vec2() * self.zoom;
    }
}

/// The first place from `origin` rightwards where a card meets none of the
/// taken ones.
fn clear_of(mut origin: Pos2, taken: &[Rect]) -> Pos2 {
    let card = |at| Rect::from_min_size(at, CARD).expand(8.);
    while taken.iter().any(|r| r.intersects(card(origin))) {
        origin.x += COLUMN;
    }
    origin
}

/// Where the nodes of the last of `chain`, a plan's versions from the first,
/// go. Each version keeps the places of the one before and only finds room for
/// its new nodes, next to what reads them. What the user placed always holds.
pub(super) fn versions_layout(chain: &[WorkflowView], saved: &layout::Layout) -> layout::Layout {
    let Some((first, later)) = chain.split_first().filter(|(_, later)| !later.is_empty()) else {
        return saved.clone();
    };
    let mut first = first.clone();
    first.layout = saved.clone();
    let mut places = Canvas::from_view(&first).positions();
    let point = |&[x, y]: &[i32; 2]| pos2(x as f32, y as f32);
    for view in later {
        let workflow = &view.workflow;
        places.extend(saved.iter().map(|(id, at)| (id.clone(), *at)));
        let mut taken: Vec<_> = workflow
            .nodes
            .iter()
            .filter_map(|node| places.get(&node.id))
            .map(|at| Rect::from_min_size(point(at), CARD))
            .collect();
        // Last first, so that what reads a new node already has its place.
        let order = workflow.order();
        for node in order.iter().rev() {
            if places.contains_key(&node.id) {
                continue;
            }
            let reader = order
                .iter()
                .filter(|n| workflow.sources(n).contains(node.id.as_str()))
                .find_map(|n| places.get(&n.id));
            let source = workflow
                .sources(node)
                .into_iter()
                .filter_map(|id| places.get(id))
                .max_by_key(|at| at[1]);
            // The row above the reader, but never above what the new node reads.
            let near = match (reader, source) {
                (Some(to), Some(from)) => {
                    let mut at = point(to);
                    at.y = (at.y - ROW).max(point(from).y);
                    at
                }
                (Some(to), None) => point(to) - vec2(0., ROW),
                (None, Some(from)) => point(from) + vec2(0., ROW),
                (None, None) => Pos2::ZERO,
            };
            let at = clear_of(near, &taken);
            taken.push(Rect::from_min_size(at, CARD));
            places.insert(node.id.clone(), [at.x as i32, at.y as i32]);
        }
    }
    places
}

fn draw_card(
    paint: &egui::Painter,
    r: Rect,
    node: &Card,
    t: &Theme,
    zoom: f32,
    selected: bool,
    hovered: bool,
    talking: bool,
) {
    let running = node.status == "运行中";
    let base = if selected {
        t.sel
    } else if hovered {
        t.hover
    } else {
        t.card
    };
    let fill = if running {
        base.lerp_to_gamma(t.run, 0.16)
    } else {
        base
    };
    let edge = if selected {
        t.accent
    } else if running {
        t.run
    } else {
        t.groove
    };
    let radius = (5. * zoom).round() as u8;
    paint.rect(
        r,
        radius,
        fill,
        Stroke::new(1.0_f32, edge),
        egui::StrokeKind::Inside,
    );
    // Its own ring, outside the border that says what is chosen, and no
    // thinner on an overview.
    if running {
        paint.rect_stroke(
            r.expand(2.),
            radius + 2,
            Stroke::new((2. * zoom).max(2.), t.run),
            egui::StrokeKind::Outside,
        );
    }
    let clipped = paint.with_clip_rect(paint.clip_rect().intersect(r.shrink(1.)));
    // Room the mark of the node under discussion takes from the title.
    let mark = |center: Pos2, size: f32| {
        if talking {
            glyph(&clipped, center, icon::CHAT_CIRCLE, size, t.accent, false);
            size + 4.
        } else {
            0.
        }
    };
    // Whether the plan's latest version added or changed this node.
    let tag = |right: Pos2, size: f32| {
        if node.mark.is_empty() || r.width() < 76. {
            return 0.;
        }
        let font = FontId::proportional(size.max(10.));
        let said = clipped.text(right, Align2::RIGHT_CENTER, node.mark, font, t.accent);
        said.width() + 4.
    };
    // The loop mark and, where the card is wide enough for it, how far.
    let cycle = |right: Pos2, size: f32| {
        let Some(progress) = &node.cycle else {
            return 0.;
        };
        let mut width = 0.;
        if !progress.is_empty() && r.width() >= 120. {
            let font = FontId::proportional((size * 0.85).max(10.));
            let said = clipped.text(right, Align2::RIGHT_CENTER, progress, font, t.run);
            width = said.width() + 2.;
        }
        let center = right - vec2(width + size / 2., 0.);
        glyph(&clipped, center, icon::REPEAT, size, t.run, false);
        width + size + 4.
    };
    // Overview cards are a different composition, not tiny versions of the
    // reading card. Keep one legible line, then hide text at map scale.
    if zoom < 0.90 {
        let center = r.center().y;
        let dot = pos2(r.left() + 10., center);
        status_dot(&clipped, dot, t, &node.status, 3.);
        let taken = mark(pos2(r.right() - 10., center), 11.);
        let taken = taken + tag(pos2(r.right() - 6. - taken, center), 10.);
        let taken = taken + cycle(pos2(r.right() - 6. - taken, center), 11.);
        if r.width() >= 76. {
            line(
                &clipped,
                pos2(r.left() + 20., center),
                &node.title,
                FontId::proportional(12.),
                t.strong,
                r.width() - 30. - taken,
            );
        } else if r.width() >= 46. && r.height() >= 17. {
            line(
                &clipped,
                pos2(r.left() + 18., center),
                &format!("#{}", node.id),
                FontId::proportional(11.),
                t.fg,
                r.width() - 24. - taken,
            );
        }
        return;
    }
    let at = |x, y| r.min + vec2(x, y) * zoom;
    let symbol = match node.kind {
        Kind::Agent => icon::ROBOT,
        Kind::Command => icon::TERMINAL,
        Kind::Human => icon::USER,
    };
    glyph(&clipped, at(16., 17.), symbol, 16. * zoom, t.fg2, false);
    let size = 13. * zoom;
    let taken = mark(pos2(r.right() - 14. * zoom, at(0., 17.).y), 14. * zoom);
    let taken = taken + tag(pos2(r.right() - 8. * zoom - taken, at(0., 17.).y), 11. * zoom);
    let taken = taken + cycle(pos2(r.right() - 8. * zoom - taken, at(0., 17.).y), 13. * zoom);
    line(
        &clipped,
        at(30., 17.),
        &node.title,
        title_font(size),
        t.strong,
        r.width() - 42. * zoom - taken,
    );
    status_dot(&clipped, at(16., 35.), t, &node.status, 3.5 * zoom);
    let info = if node.activity.is_empty() {
        &node.caption
    } else {
        &node.activity
    };
    line(
        &clipped,
        at(30., 35.),
        &if node.status.is_empty() {
            info.clone()
        } else {
            format!("{} · {}", node.status, info)
        },
        FontId::proportional((11.5 * zoom).max(11.)),
        t.fg2,
        r.width() - 40. * zoom,
    );
}

impl App {
    /// `composer` is whether there is room for the new-run box.
    pub(super) fn graph_workspace(&mut self, ui: &mut egui::Ui, composer: bool) {
        let t = theme(ui.ctx());
        let well = ui.max_rect();
        ui.painter().rect(
            well,
            6,
            t.well,
            Stroke::new(1.0_f32, t.groove),
            egui::StrokeKind::Inside,
        );
        let facts = self.facts();
        let tools = Rect::from_min_size(well.min, vec2(well.width(), PANEL_HEADER));
        let below = facts.as_ref().map_or(0., |f| f.rows() as f32 * plan::FACT_ROW + 4.);
        let header = Rect::from_min_size(well.min, tools.size() + vec2(0., below));
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(tools.shrink2(vec2(10., 0.))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    if self.work.preview.is_some() {
                        ui.label(title(t, "工作流预览", 12.));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.canvas_tools(ui);
                        if let Some(facts) = &facts {
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| self.fact_lead(ui, facts),
                            );
                        }
                    });
                });
            },
        );
        if let Some(facts) = &facts {
            let lines = Rect::from_min_max(pos2(well.left(), tools.bottom()), header.max);
            self.fact_lines(ui, facts, lines);
        }
        ui.painter().hline(
            header.x_range(),
            header.bottom(),
            Stroke::new(1.0_f32, t.groove),
        );
        let content = Rect::from_min_max(pos2(well.left(), header.bottom() + 1.), well.max);
        let dock = self
            .composer
            .as_ref()
            .filter(|_| composer)
            .map_or(0., |c| c.height.min(content.height() * 0.65) + 24.);
        let graph = Rect::from_min_max(
            content.min,
            pos2(
                content.right(),
                (content.bottom() - dock).max(content.top() + 80.),
            ),
        );
        let previous = self.canvas.selected;
        let prev_edge = self.canvas.selected_edge.clone();
        self.canvas.talking = self.talking_node();
        self.offer();
        ui.scope_builder(egui::UiBuilder::new().max_rect(graph), |ui| {
            self.canvas.draw(ui);
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(graph), |ui| {
            ui.set_clip_rect(graph);
            self.title_box(ui);
        });
        if let Some((id, start)) = self.canvas.dropped.take() {
            self.keep_position(&id, start);
        }
        // From a menu here or in the toolbar, or a line just drawn.
        if let Some(command) = self.canvas.command.take() {
            self.perform(command);
            ui.ctx().request_repaint();
        }
        if self.canvas.selected_edge != prev_edge && self.canvas.selected_edge.is_some() {
            self.work.follow = false;
            self.work.change_open = false;
            ui.ctx().request_repaint();
        }
        if self.canvas.selected != previous || self.canvas.clicked {
            self.work.follow = false;
            self.work.change_open = false;
            let result = self.sync_inspector();
            self.report(result);
            ui.ctx().request_repaint();
        }
        let busy = self.job.is_some() || self.work.busy();
        let requirement = self.composer.as_mut().filter(|_| composer);
        if let Some(composer) = requirement
            && composer.show(ui.ctx(), content, busy, None)
            && let Some(dir) = self.work.dir.clone()
        {
            let action = background::Action::Start(dir, composer.text());
            let result = self.launch(action);
            self.report(result);
        }
    }

    fn canvas_tools(&mut self, ui: &mut egui::Ui) {
        let t = theme(ui.ctx());
        ui.spacing_mut().item_spacing.x = 2.;
        if icon_button_with(ui, icon::CORNERS_OUT, "总览全部节点", 26., false).clicked() {
            self.canvas.fit();
        }
        if ui
            .add_sized(
                vec2(46., 26.),
                egui::Button::new(
                    RichText::new(format!("{:.0}%", self.canvas.zoom * 100.))
                        .size(12.)
                        .color(t.fg),
                )
                .frame(false),
            )
            .on_hover_text("滚轮缩放，点击恢复 100%")
            .clicked()
        {
            self.canvas.zoom_button = Some(1. / self.canvas.zoom);
        }
    }

    /// What the menus may offer for what is on show.
    fn offer(&mut self) {
        let editable = self.editable();
        let offers = &mut self.canvas.offers;
        offers.edit = editable;
        // An earlier version is only there to be read.
        let current = self.work.shown.is_none();
        offers.workflow = self.work.dir.is_some() && current;
        offers.roles = self.work.addable.clone();
        let idle = self.job.is_none()
            && current
            && self.work.run_id.is_some()
            && !self.work.busy();
        offers.rerun = self
            .work
            .steps
            .iter()
            .filter(|s| idle && !s.superseded && s.status != flow::StepStatus::Waiting)
            .map(|s| s.node.clone())
            .collect();
        // What a line being drawn would be refused for, by where it ends.
        self.canvas.refusals.clear();
        let (Some(from), Some(dir), Some(session)) =
            (self.canvas.drawing_from(), &self.work.dir, self.session())
        else {
            return;
        };
        let refusals = session
            .doc
            .nodes
            .iter()
            .filter_map(|node| {
                let refusal = session.doc.clone().link(dir, from, &node.id).err()?;
                Some((node.id.clone(), format!("{refusal:#}")))
            })
            .collect();
        self.canvas.refusals = refusals;
    }

    /// The menu for adding nodes, for a definition that can be edited.
    pub(super) fn edit_tools(&mut self, ui: &mut egui::Ui) {
        if !self.editable() {
            return;
        }
        ui.menu_button("+ 节点", |ui| self.canvas.add_menu(ui, None));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::probe::Probe;
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn a_new_plan_moves_no_node_and_marks_what_changed() -> Result<()> {
        let node = |id: &str, reads: &[&str]| {
            serde_json::json!({"id":id,"title":id,"kind":"command","run":["v"],"reads":reads})
        };
        let view = |nodes: Vec<serde_json::Value>| -> Result<WorkflowView> {
            Ok(serde_json::from_value(serde_json::json!({
                "workflow": {"format":1,"name":"t","commands":{"v":["v"]},"nodes":nodes},
                "bodies": {},
            }))?)
        };
        let before = view(vec![
            node("plan", &[]),
            node("implement", &["plan.log"]),
            node("check", &["implement.log"]),
        ])?;
        let after = view(vec![
            node("plan", &[]),
            node("diagnose", &["plan.log"]),
            node("implement", &["plan.log", "diagnose.log"]),
            node("check", &["implement.log"]),
        ])?;
        let saved = layout::Layout::from([("check".into(), [500, 300])]);
        let mut placed = before.clone();
        placed.layout = saved.clone();
        let old = Canvas::from_view(&placed).positions();
        let chain = [before, after];
        let new = versions_layout(&chain, &saved);
        let card = |at: [i32; 2]| Rect::from_min_size(pos2(at[0] as f32, at[1] as f32), CARD);
        for (id, at) in &old {
            assert_eq!(new[id], *at, "{id}");
            assert!(!card(new["diagnose"]).intersects(card(*at)), "{id}");
        }
        // In the row above what reads it.
        assert_eq!(new["diagnose"][1], old["plan"][1]);
        assert_eq!(
            flow::changed_nodes(&chain[0], &chain[1]),
            [("diagnose".into(), true), ("implement".into(), false)].into()
        );
        Ok(())
    }

    #[test]
    fn zoom_keeps_pointer_anchor_and_limits() {
        let mut canvas = Canvas::default();
        let anchor = vec2(275., 190.);
        for (multiple, zoom) in [(0.01, MIN_ZOOM), (100., MAX_ZOOM)] {
            canvas.zoom_at(anchor, multiple);
            assert_eq!(canvas.zoom, zoom);
            assert!((canvas.pan + anchor * zoom - anchor).length() < 0.001);
        }
    }

    #[test]
    fn selection_highlights_only_connected_paths() {
        let link = |from, to| Link {
            from,
            to,
        };
        let canvas = Canvas {
            links: vec![link(0, 1), link(1, 2), link(0, 3), link(4, 2)],
            ..Default::default()
        };
        assert_eq!(canvas.focus_path(1), HashSet::from([0, 1, 2]));
    }

    fn render_app(app: &mut App, ctx: &egui::Context, size: Vec2) -> Vec<String> {
        use eframe::App as _;
        let mut frame = eframe::Frame::_new_kittest();
        let mut labels = Vec::new();
        for _ in 0..3 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ctx| app.update(ctx, &mut frame),
            );
            labels = output
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect();
        }
        labels
    }

    #[test]
    fn weft_dev_layout_and_string_focus_work_in_both_themes() -> Result<()> {
        use weft::view_control::{self, Command};
        use std::time::{Duration, Instant};
        let repo = tempfile::tempdir()?;
        sys::git(repo.path(), &["init"])?;
        let source = flow::Workflow::load(Path::new("workflows/weft-dev"))?;
        source.save(&repo.path().join("workflows/weft-dev"))?;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.path().into()));
        assert!(app.last_error.is_none(), "{:?}", app.last_error);
        assert_eq!(app.canvas.cards.len(), 6);
        assert_eq!(app.canvas.links.len(), 10);
        assert_eq!(app.canvas.returns.len(), 3);
        assert!(app.canvas.links.iter().any(|link| {
            app.canvas.cards[link.from].id == "approve" && app.canvas.cards[link.to].id == "review"
        }));
        for link in &app.canvas.links {
            assert!(app.canvas.cards[link.from].rect().bottom() < app.canvas.cards[link.to].origin.y);
        }
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                render_app(&mut app, &ctx, size);
                app.canvas.fit();
                let labels = render_app(&mut app, &ctx, size);
                let area = app.canvas.viewport.unwrap();
                assert!(
                    area.bottom() <= size.y - STATUS_HEIGHT - app.composer.as_ref().unwrap().height
                );
                let bounds = app.canvas.screen_rect(area.min, app.canvas.bounds());
                assert!(area.expand(1.).contains_rect(bounds), "{area:?} {bounds:?}");
                if size.x > 1000. {
                    assert!(labels.iter().any(|s| s == "打回 0/5"), "{labels:?}");
                    assert!(labels.iter().any(|s| s == "确认方案"), "{labels:?}");
                }
            }
        }
        for command in [
            Command::Focus("approve".into()),
            Command::Inspect,
            Command::Fit,
        ] {
            let state = std::thread::scope(|scope| -> Result<_> {
                let worker = scope.spawn(|| view_control::request(repo.path(), command));
                let start = Instant::now();
                while !worker.is_finished() && start.elapsed() < Duration::from_secs(4) {
                    render_app(&mut app, &ctx, vec2(1180., 760.));
                    std::thread::sleep(Duration::from_millis(10));
                }
                worker.join().unwrap()
            })?;
            assert_eq!(state.node_id.as_deref(), Some("approve"));
            assert_eq!(state.tab.as_deref(), Some("definition"));
            assert_eq!(state.panel.as_deref(), Some("docked"));
            assert_eq!(state.nodes.len(), 6);
            assert!(state.workflow.unwrap().ends_with("workflows/weft-dev"));
        }
        Ok(())
    }

    /// What the run recorded as its definition.
    fn home_snapshot(engine: &flow::Flow) -> Result<String> {
        Ok(serde_json::to_string(&engine.workflow(1)?.view())?)
    }

    #[test]
    fn app_follows_live_run_to_the_human_form_and_preserves_manual_selection() -> Result<()> {
        use std::fs;
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let path = repo.join("workflows/a");
        fs::create_dir_all(path.join("nodes"))?;
        fs::write(
            path.join("workflow.json"),
            r#"{"name":"本地检查","format":1,"commands":{"version":["git","--version"]},"nodes":[
            {"id":"check","kind":"command","title":"检查","run":["version"]},
            {"id":"approve","kind":"human","title":"核对","reads":["check.log"],"on_fail":{"goto":"check","max":2}}
        ]}"#,
        )?;
        fs::write(path.join("nodes/check.md"), "检查版本")?;
        fs::write(path.join("nodes/approve.md"), "核对版本")?;
        sys::git(&repo, &["init"])?;
        sys::git(&repo, &["add", "-A"])?;
        sys::git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "init",
            ],
        )?;
        let home = temp.path().join("home");
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.clone()));
        app.db = Some(flow::Flow::open_in(home.clone())?);
        app.work.starting = Some(0);
        let engine = flow::Flow::open_in(home)?;
        engine.start_text(&path, &repo, "测试", &|_| {})?;
        let labels = render_app(&mut app, &ctx, vec2(1180., 760.));
        assert_eq!(app.work.run_id, Some(1), "{:?}", app.last_error);
        assert_eq!(app.canvas.selected_id(), Some("approve"));
        assert_eq!(app.work.inspect.inputs.len(), 1);
        assert!(labels.iter().any(|s| s == "通过"), "{labels:?}");
        assert!(labels.iter().any(|s| s == "打回"));
        let conversation = app.chat.current.clone();
        app.choose_node("check", true)?;
        assert_eq!(app.chat.current, conversation);
        let labels = render_app(&mut app, &ctx, vec2(1180., 760.));
        assert!(labels.iter().any(|s| s == "命令日志"), "{labels:?}");
        assert!(labels.iter().any(|s| s == "从此节点重跑"));
        assert_eq!(app.work.inspect.count, 4);
        app.work.poll_at = None;
        // A card held while the run moves on stays with the pointer, and its
        // place goes to the source workflow alone.
        render_app(&mut app, &ctx, vec2(1180., 760.));
        let snapshot = home_snapshot(&engine)?;
        let mut ui = Probe::new(&ctx);
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        // A card's menu leads to the same confirmation as the button.
        let card = at(&app, "check");
        ui.right_click(&mut app, card);
        assert!(!ui.labels().contains(&"删除"));
        let entry = ui.find(|text, at| text == "从此节点重跑" && at.distance(card) < 160.);
        ui.click(&mut app, entry);
        assert!(app.work.inspect.confirm_rerun, "{}", app.status);
        assert_eq!(app.canvas.selected_id(), Some("check"));
        assert!(ui.shows("确认重跑"), "{:?}", ui.labels());
        app.choose_node("check", false)?;
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        let from = at(&app, "approve");
        ui.drag(&mut app, from, from + vec2(40., 30.));
        let held = app.canvas.positions()["approve"];
        app.work.poll_at = None;
        engine.rerun(1, "check", &|_| {})?;
        ui.settle(&mut app);
        assert_eq!(app.work.latest().unwrap().attempt, 2);
        assert_eq!(app.canvas.positions()["approve"], held);
        ui.hover(&mut app, from + vec2(70., 50.));
        ui.release(&mut app, from + vec2(70., 50.));
        let placed = app.canvas.positions()["approve"];
        assert_ne!(placed, held);
        assert_eq!(flow::layout::load(&path)?["approve"], placed);
        assert_eq!(home_snapshot(&engine)?, snapshot);
        assert!(!engine.product(1).with_file_name("workflow").join("layout.json").exists());
        render_app(&mut app, &ctx, vec2(1180., 760.));
        assert_eq!(app.canvas.selected_id(), Some("check"));
        assert_eq!(app.work.inspect.count, 4);
        assert_eq!(app.work.inspect.step, Some(3));
        assert_eq!(app.work.latest().unwrap().attempt, 2);
        Ok(())
    }

    #[test]
    fn both_themes_render_three_panes_in_an_empty_repository() -> Result<()> {
        use eframe::App as _;

        let repo = tempfile::tempdir()?;
        sys::git(repo.path(), &["init"])?;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.path().into()));
        assert!(app.last_error.is_none());
        let mut frame = eframe::Frame::_new_kittest();
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| app.update(ctx, &mut frame));
                let area = app.canvas.viewport.unwrap();
                // Sidebar, conversation, then the workflow panel.
                assert!(
                    area.is_positive()
                        && area.left() >= 164. + CHAT_MIN
                        && area.right() <= size.x
                );
                assert!(
                    area.top() >= TITLE_HEIGHT + PANEL_HEADER
                        && area.bottom() <= size.y - STATUS_HEIGHT
                );
                assert!(output.shapes.iter().any(|item| matches!(&item.shape,
                    egui::Shape::Rect(r) if r.fill == palette.well && r.rect.contains_rect(area))));
            }
        }
        Ok(())
    }

    #[test]
    fn fit_focus_and_resize_keep_the_selection_in_view() -> Result<()> {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let mut canvas = Canvas::default();
        for (id, x) in [("plan", 0.), ("check", 850.)] {
            canvas.cards.push(Card {
                id: id.into(),
                title: id.into(),
                kind: Kind::Command,
                status: "未运行".into(),
                caption: String::new(),
                activity: String::new(),
                mark: "",
                cycle: None,
                origin: pos2(x, 32.),
            });
        }
        canvas.links.push(Link { from: 0, to: 1 });
        let render = |canvas: &mut Canvas, width| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 360.))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| canvas.draw(ui));
            });
            let area = canvas.viewport.unwrap();
            assert!(area.contains_rect(canvas.screen_rect(area.min, canvas.cards[1].rect())));
        };
        canvas.fit();
        render(&mut canvas, 680.);
        assert!(canvas.zoom < 0.90);
        canvas.focus_id("check")?;
        render(&mut canvas, 680.);
        assert_eq!(canvas.zoom, 1.);
        render(&mut canvas, 320.);
        Ok(())
    }

    impl Canvas {
        pub(in crate::ui) fn viewport(&self) -> Rect {
            self.viewport.unwrap()
        }

        pub(in crate::ui) fn zoom(&self) -> f32 {
            self.zoom
        }

        /// A point of the line from one node to another, clear of the cards.
        pub(in crate::ui) fn point_on(&self, from: &str, to: &str) -> Pos2 {
            let wires = self.wires().into_iter().zip(self.routes());
            let cards: Vec<_> = self.cards.iter().map(|c| c.rect().expand(10.)).collect();
            let (_, route) = wires
                .into_iter()
                .find(|(w, _)| self.cards[w.from].id == from && self.cards[w.to].id == to)
                .unwrap();
            let point = [0.5, 0.4, 0.6, 0.3, 0.7]
                .map(|f| route::along(&route.points, f))
                .into_iter()
                .find(|p| !cards.iter().any(|c| c.contains(*p)))
                .unwrap();
            self.viewport().min + self.pan + point.to_vec2() * self.zoom
        }
    }

    /// A window on a project holding the development workflow, fully in view.
    pub(in crate::ui) fn window() -> Result<(tempfile::TempDir, PathBuf, egui::Context, App, Probe)> {
        let repo = tempfile::tempdir()?;
        sys::git(repo.path(), &["init"])?;
        let dir = repo.path().join("workflows/weft-dev");
        flow::Workflow::load(Path::new("workflows/weft-dev"))?.save(&dir)?;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.path().into()));
        let mut ui = Probe::new(&ctx);
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        // The application resolves the project, so take its spelling.
        let dir = app.work.dir.clone().unwrap_or(dir);
        Ok((repo, dir, ctx, app, ui))
    }

    pub(in crate::ui) fn at(app: &App, id: &str) -> Pos2 {
        let canvas = &app.canvas;
        let card = canvas.cards.iter().find(|c| c.id == id).unwrap();
        canvas
            .screen_rect(canvas.viewport.unwrap().min, card.rect())
            .center()
    }

    pub(in crate::ui) fn move_node(app: &mut App, ui: &mut Probe, id: &str, by: Vec2) {
        let from = at(app, id);
        ui.drag(app, from, from + by);
        ui.release(app, from + by);
    }

    #[test]
    fn dragging_places_a_node_and_the_place_is_kept() -> Result<()> {
        let (repo, dir, ctx, mut app, mut ui) = window()?;
        let manifest = std::fs::read(dir.join("workflow.json"))?;
        let before = app.canvas.positions();

        // A click chooses, a drag on empty space pans: neither writes.
        let card = at(&app, "plan");
        ui.click(&mut app, card);
        assert_eq!(app.canvas.selected_id(), Some("plan"));
        let pan = app.canvas.pan;
        let empty = app.canvas.viewport.unwrap().left_bottom() + vec2(12., -12.);
        ui.drag(&mut app, empty, empty + vec2(20., -10.));
        ui.release(&mut app, empty + vec2(20., -10.));
        assert_eq!(app.canvas.pan, pan + vec2(20., -10.));
        assert!(!dir.join("layout.json").exists());

        // Esc puts a dragged card back and keeps the selection.
        let from = at(&app, "implement");
        ui.drag(&mut app, from, from + vec2(60., 30.));
        assert_ne!(app.canvas.positions()["implement"], before["implement"]);
        ui.key(&mut app, egui::Key::Escape, egui::Modifiers::NONE);
        ui.release(&mut app, from + vec2(60., 30.));
        assert_eq!(app.canvas.positions(), before);
        assert_eq!(app.canvas.selected_id(), Some("plan"));
        assert!(!dir.join("layout.json").exists());

        let zoom = app.canvas.zoom;
        move_node(&mut app, &mut ui, "implement", vec2(90., 40.));
        let moved = app.canvas.positions();
        let [x, y] = before["implement"];
        let expected = vec2(x as f32, y as f32) + vec2(90., 40.) / zoom;
        let found = vec2(moved["implement"][0] as f32, moved["implement"][1] as f32);
        assert!((found - expected).length() <= 1.5, "{found:?} {expected:?}");
        // The first move writes everything down, so nothing else shifts.
        assert_eq!(flow::layout::load(&dir)?, moved);
        for (id, position) in &before {
            assert_eq!(&moved[id] == position, id != "implement", "{id}");
        }
        assert_eq!(app.canvas.selected_id(), Some("plan"));
        assert_eq!(std::fs::read(dir.join("workflow.json"))?, manifest);

        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let again = App::new(&cc, Some(repo.path().into()));
        assert_eq!(again.canvas.positions(), moved);

        // The overview still holds everything after a card is taken far away.
        move_node(&mut app, &mut ui, "review", vec2(-150., 110.));
        for _ in 0..3 {
            move_node(&mut app, &mut ui, "review", vec2(-30., 60.));
            app.canvas.fit();
            ui.settle(&mut app);
        }
        let area = app.canvas.viewport.unwrap();
        let bounds = app.canvas.screen_rect(area.min, app.canvas.bounds());
        assert!(area.expand(1.).contains_rect(bounds), "{area:?} {bounds:?}");

        // Double click still brings a card to reading size.
        let card = at(&app, "plan");
        ui.click(&mut app, card);
        ui.click(&mut app, card);
        for _ in 0..20 {
            ui.settle(&mut app);
        }
        assert_eq!(app.canvas.zoom, 1.);

        // The menu puts everything back.
        let corner = app.canvas.viewport().min + vec2(10., 10.);
        ui.right_click(&mut app, corner);
        let arrange = ui.find(|text, _| text == "自动排列");
        ui.click(&mut app, arrange);
        assert_eq!(app.canvas.positions(), before);
        assert!(!dir.join("layout.json").exists());
        Ok(())
    }

    #[test]
    fn a_node_without_a_position_keeps_clear_of_the_placed_ones() -> Result<()> {
        let mut view = flow::Workflow::load(Path::new("workflows/weft-dev"))?.view();
        let automatic = Canvas::from_view(&view).positions();
        // One card moved onto where another would go.
        let ids: Vec<_> = automatic.keys().cloned().collect();
        view.layout = [(ids[0].clone(), automatic[&ids[1]])].into();
        let canvas = Canvas::from_view(&view);
        for (i, a) in canvas.cards.iter().enumerate() {
            for b in &canvas.cards[i + 1..] {
                assert!(!a.rect().intersects(b.rect()), "{} {}", a.id, b.id);
            }
        }
        Ok(())
    }

    #[test]
    fn a_damaged_or_unwritable_layout_is_reported_and_left_alone() -> Result<()> {
        let (repo, dir, ctx, mut app, mut ui) = window()?;
        let automatic = app.canvas.positions();
        std::fs::write(dir.join("layout.json"), "{")?;
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        app = App::new(&cc, Some(repo.path().into()));
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        assert_eq!(app.canvas.positions(), automatic);
        assert!(app.status.starts_with("节点位置没有读到"), "{}", app.status);
        move_node(&mut app, &mut ui, "plan", vec2(80., 0.));
        assert!(app.status.starts_with("节点位置没有保存"), "{}", app.status);
        assert_ne!(app.canvas.positions()["plan"], automatic["plan"]);
        assert_eq!(std::fs::read_to_string(dir.join("layout.json"))?, "{");
        app.arrange();
        assert!(app.work.layout_error.is_none());
        assert!(!dir.join("layout.json").exists());
        Ok(())
    }

    #[test]
    fn a_position_that_cannot_be_written_holds_for_now_and_is_reported() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let file = dir.join("layout.json");
        let before = app.canvas.positions();
        // Something else in the way of the file.
        std::fs::create_dir(&file)?;
        move_node(&mut app, &mut ui, "plan", vec2(70., 10.));
        assert!(app.status.starts_with("节点位置没有保存"), "{}", app.status);
        assert_ne!(app.canvas.positions()["plan"], before["plan"]);
        std::fs::remove_dir(&file)?;

        // Readable but not replaceable, which only Windows refuses.
        #[cfg(windows)]
        {
            move_node(&mut app, &mut ui, "plan", vec2(-20., 0.));
            assert!(app.work.layout_error.is_none());
            let saved = std::fs::read(&file)?;
            let mut permissions = std::fs::metadata(&file)?.permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&file, permissions.clone())?;
            let held = app.canvas.positions()["check"];
            move_node(&mut app, &mut ui, "check", vec2(60., 0.));
            assert!(app.status.starts_with("节点位置没有保存"), "{}", app.status);
            assert_ne!(app.canvas.positions()["check"], held);
            assert_eq!(std::fs::read(&file)?, saved);
            assert_eq!(std::fs::read_dir(&dir)?.count(), 3, "不留临时文件");
            permissions.set_readonly(false);
            std::fs::set_permissions(&file, permissions)?;
        }
        Ok(())
    }

    #[test]
    fn far_off_positions_are_ignored_and_the_farthest_allowed_still_route() -> Result<()> {
        let (repo, dir, ctx, app, mut ui) = window()?;
        let automatic = app.canvas.positions();
        let far = flow::layout::LIMIT;
        std::fs::write(
            dir.join("layout.json"),
            format!(
                r#"{{"version":1,"nodes":{{"plan":{{"x":2000000000,"y":-2000000000}},
                "approve":{{"x":{far},"y":{far}}},"review":{{"x":-{far},"y":-{far}}}}}}}"#
            ),
        )?;
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(repo.path().into()));
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        let found = app.canvas.positions();
        assert_eq!(found["plan"], automatic["plan"]);
        assert_eq!(found["approve"], [far, far]);
        assert_eq!(found["review"], [-far, -far]);
        assert!(app.work.layout_error.is_none());
        assert!(flow::layout::update(&dir, &[("plan".into(), Some([far + 1, 0]))].into()).is_err());
        Ok(())
    }

    #[test]
    fn a_proposal_preview_moves_only_on_screen() -> Result<()> {
        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let view = flow::Workflow::load(&dir)?.view();
        app.clear_canvas();
        app.canvas = Canvas::from_view(&view);
        app.work.view = Some(view);
        ui.settle(&mut app);
        app.canvas.fit();
        ui.settle(&mut app);
        let before = app.canvas.positions();
        move_node(&mut app, &mut ui, "plan", vec2(80., 20.));
        assert_ne!(app.canvas.positions()["plan"], before["plan"]);
        assert!(!dir.join("layout.json").exists());
        Ok(())
    }

    /// A canvas of command nodes written as in `workflow.json`.
    fn commands(nodes: serde_json::Value) -> Result<(WorkflowView, Canvas)> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("nodes"))?;
        for node in nodes.as_array().context("nodes")? {
            let id = node["id"].as_str().context("id")?;
            std::fs::write(dir.path().join(format!("nodes/{id}.md")), "说明")?;
        }
        std::fs::write(
            dir.path().join("workflow.json"),
            serde_json::json!({"name":"循环","format":1,
                "commands":{"ok":["git","--version"]},"nodes":nodes})
            .to_string(),
        )?;
        let view = flow::Workflow::load(dir.path())?.view();
        let canvas = Canvas::from_view(&view);
        Ok((view, canvas))
    }

    fn step(id: i64, node: &str, status: flow::StepStatus, item: Option<usize>) -> Step {
        Step {
            superseded: false,
            id,
            node: node.into(),
            attempt: 1,
            trigger: flow::Trigger::Forward,
            cause: None,
            status,
            before: String::new(),
            after: String::new(),
            more: 0,
            reason: String::new(),
            ending: None,
            activity: String::new(),
            denied: Default::default(),
            usage: Default::default(),
            started: String::new(),
            finished: None,
            item: item.map(|index| flow::Item {
                each: "check".into(),
                since: 1,
                index,
                total: 3,
                text: "椅子".into(),
            }),
        }
    }

    fn cycles(canvas: &Canvas) -> Vec<Option<&str>> {
        canvas.cards.iter().map(|c| c.cycle.as_deref()).collect()
    }

    #[test]
    fn a_return_line_marks_the_card_it_comes_back_to() -> Result<()> {
        use flow::StepStatus::{Failed, Passed, Running};
        let node = |id: &str, back: bool| {
            let mut node = serde_json::json!({"id":id,"title":id,"kind":"command","run":["ok"]});
            if back {
                node["reads"] = serde_json::json!(["make.log"]);
                node["on_fail"] = serde_json::json!({"goto":"make","max":2});
            }
            node
        };
        let (view, mut canvas) = commands([node("make", false), node("try", true)].into())?;
        assert_eq!(cycles(&canvas), [Some(""), None]);
        let mut back = step(3, "make", Running, None);
        back.cause = Some(2);
        let steps = [
            step(1, "make", Passed, None),
            step(2, "try", Failed, None),
            back,
        ];
        canvas.update_steps(&view, &steps);
        assert_eq!(cycles(&canvas), [Some("1/2"), None]);

        // Two lines back to one card have no one number.
        let nodes = [node("make", false), node("try", true), node("look", true)];
        let (view, mut canvas) = commands(nodes.into())?;
        canvas.update_steps(&view, &steps);
        assert_eq!(cycles(&canvas), [Some(""), None, None]);
        Ok(())
    }

    #[test]
    fn every_step_of_a_loop_over_a_list_says_which_item_it_is_on() -> Result<()> {
        use flow::StepStatus::{Passed, Running};
        let (view, mut canvas) = commands(serde_json::json!([
            {"id":"plan","title":"清单","kind":"command","run":["ok"],"gives":{"items":{"list":"物件"}}},
            {"id":"make","title":"做","kind":"command","reads":["run.item"],"run":["ok"]},
            {"id":"check","title":"检查","kind":"command","reads":["make.log"],"run":["ok"],
             "each":{"list":"plan.items","goto":"make"}},
            {"id":"done","title":"收尾","kind":"command","reads":["check.log"],"run":["ok"]},
        ]))?;
        assert_eq!(cycles(&canvas), [None, Some(""), Some(""), None]);
        canvas.update_steps(
            &view,
            &[
                step(1, "plan", Passed, None),
                step(2, "make", Passed, Some(1)),
                step(3, "check", Passed, Some(1)),
                step(4, "make", Running, Some(2)),
            ],
        );
        let second = Some("第 2/3 项");
        assert_eq!(cycles(&canvas), [None, second, second, None]);
        Ok(())
    }

    #[test]
    fn a_running_card_is_ringed_at_any_size_and_nothing_repaints_without_one() -> Result<()> {
        let (view, mut canvas) = commands(serde_json::json!([
            {"id":"make","title":"做","kind":"command","run":["ok"]},
        ]))?;
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let run = theme(&ctx).run;
        let mut ringed = |canvas: &mut Canvas, zoom: f32| {
            let mut found = None;
            for _ in 0..3 {
                canvas.fit = false;
                canvas.initial_view = false;
                canvas.zoom = zoom;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600., 400.))),
                    ..Default::default()
                };
                let out = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| canvas.draw(ui));
                });
                let ring = out.shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.color == run && r.stroke.width >= 2.)
                });
                let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                found = Some((ring, delay));
            }
            found.unwrap()
        };
        for zoom in [1., 0.3] {
            canvas.update_steps(&view, &[]);
            assert_eq!(ringed(&mut canvas, zoom), (false, std::time::Duration::MAX));
            canvas.update_steps(&view, &[step(1, "make", flow::StepStatus::Running, None)]);
            assert!(ringed(&mut canvas, zoom).0, "{zoom}");
            canvas.selected = Some(0);
            assert!(ringed(&mut canvas, zoom).0, "{zoom}");
            canvas.selected = None;
        }
        Ok(())
    }

    #[test]
    fn lines_are_painted_under_the_cards_and_can_be_picked() -> Result<()> {
        let mut view = flow::Workflow::load(Path::new("workflows/weft-dev"))?.view();
        // Targets beside, above and on top of their sources.
        let places = [[0, 0], [300, 0], [300, -150], [320, -130], [0, 200], [600, 80]];
        view.layout = view
            .workflow
            .nodes
            .iter()
            .zip(places)
            .map(|(node, at)| (node.id.clone(), at))
            .collect();
        let mut canvas = Canvas::from_view(&view);
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let render = |canvas: &mut Canvas, events| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 700.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| canvas.draw(ui));
            })
        };
        render(&mut canvas, Vec::new());
        let shapes = render(&mut canvas, Vec::new()).shapes;
        let size = CARD * canvas.zoom;
        let first_card = shapes
            .iter()
            .position(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if (r.rect.size() - size).length() < 2.)
            })
            .context("没有画卡片")?;
        let lines: Vec<_> = shapes
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                matches!(s.shape, egui::Shape::Path(_) | egui::Shape::LineSegment { .. })
            })
            .map(|(i, _)| i)
            .collect();
        assert!(!lines.is_empty());
        assert!(lines.iter().all(|&i| i < first_card), "{lines:?} {first_card}");

        // A click on a stretch of line clear of every card picks it.
        let origin = canvas.viewport.unwrap().min;
        let (wire, point) = canvas
            .wires()
            .into_iter()
            .zip(canvas.routes())
            .find_map(|(wire, route)| {
                let x = route.channel?;
                let point = [0.5, 0.4, 0.6]
                    .map(|f| route::along(&route.points, f))
                    .into_iter()
                    .find(|p| (p.x - x).abs() < 1.)?;
                Some((wire, point))
            })
            .context("没有走通道的线")?;
        let pos = origin + canvas.pan + point.to_vec2() * canvas.zoom;
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        render(&mut canvas, vec![egui::Event::PointerMoved(pos)]);
        render(&mut canvas, vec![button(true)]);
        render(&mut canvas, vec![button(false)]);
        let picked = canvas.selected_edge.clone().context("没有点中连线")?;
        assert_eq!(picked.from, canvas.cards[wire.from].id);
        assert_eq!(picked.to, canvas.cards[wire.to].id);

        // Choosing a node lights the lines on it and no others, on top; a
        // chosen line is lit alone.
        let accent = theme(&ctx).accent;
        let lit = |canvas: &mut Canvas| -> Vec<bool> {
            render(canvas, Vec::new())
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Path(p) if !p.closed => Some(
                        matches!(p.stroke.color, egui::epaint::ColorMode::Solid(c) if c == accent),
                    ),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(lit(&mut canvas).iter().filter(|&&on| on).count(), 1);
        canvas.selected_edge = None;
        canvas.select_id("check")?;
        let found = lit(&mut canvas);
        let check = canvas.selected.context("没有选中")?;
        let on_it = canvas
            .links
            .iter()
            .filter(|l| l.from == check || l.to == check)
            .count();
        assert!(on_it > 0 && on_it < canvas.links.len());
        assert_eq!(found.iter().filter(|&&on| on).count(), on_it, "{found:?}");
        assert!(found.iter().rev().take(on_it).all(|&on| on), "{found:?}");
        Ok(())
    }

    #[test]
    fn shared_roles_load_and_the_edge_editor_renders_in_both_themes() -> Result<()> {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut frame = eframe::Frame::_new_kittest();
        let mut app = App::new(&cc, Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))));
        assert!(
            app.work
                .roles
                .iter()
                .any(|r| r.id == "independent-review" && r.version == "1.0.0"),
            "shared role library should be loaded on project open"
        );
        let mut run_frame = |app: &mut App, palette: &'static Theme| {
            apply_theme(&ctx, palette);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 760.))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.update(ctx, &mut frame));
        };
        for palette in THEMES {
            // Canvas selected edge editor view (both solid and dashed back edge)
            app.canvas.selected = None;
            app.canvas.selected_edge = Some(SelectedEdge {
                from: "plan".into(),
                to: "approve".into(),
                back: false,
            });
            run_frame(&mut app, palette);
            app.canvas.selected_edge = Some(SelectedEdge {
                from: "review".into(),
                to: "implement".into(),
                back: true,
            });
            run_frame(&mut app, palette);
            app.canvas.selected_edge = None;
        }
        Ok(())
    }
}
