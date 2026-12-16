use super::*;
use egui::{Align2, FontId, Sense, Vec2, pos2};
use pinode::cycle::IssueBoards;
use pinode::view_control::ViewState;
use std::collections::{HashMap, HashSet};

const MIN_ZOOM: f32 = 0.16;
const READABLE_ZOOM: f32 = 0.60;
const MAX_ZOOM: f32 = 1.90;
const COLUMN_GAP: f32 = 36.0;
const ROW_GAP: f32 = 12.0;
const CLEARANCE: f32 = 10.0;

#[derive(Default)]
struct Layout {
    children: HashMap<Option<i64>, Vec<usize>>,
    rects: Vec<Rect>,
}

impl Layout {
    fn new(nodes: &[Node], boards: &IssueBoards) -> Self {
        let column_step = CARD.x + COLUMN_GAP;
        let row_step = CARD.y + ROW_GAP;
        let mut layout = Self {
            children: HashMap::new(),
            rects: vec![Rect::NOTHING; nodes.len()],
        };
        for (index, node) in nodes.iter().enumerate() {
            if boards.owner(node.id).is_none() {
                // Older CLI-created branches under an Issue still need a visible parent.
                let parent = node.parent.map(|id| boards.owner(id).unwrap_or(id));
                layout.children.entry(parent).or_default().push(index);
            }
        }
        let roots = layout.children.get(&None).map_or(&[][..], Vec::as_slice);
        let mut occupied = Vec::with_capacity(nodes.len());
        // Modules retain their saved architecture positions. Branch cards use
        // dedicated rows and route around every module and earlier branch.
        for &root in roots {
            let module = &nodes[root];
            let rect = Rect::from_min_size(pos2(module.x, module.y), CARD);
            layout.rects[root] = rect;
            occupied.push(rect);
        }
        for &root in roots {
            let origin = layout.rects[root].min;
            let mut next_y = origin.y;
            let mut pending = Vec::new();
            let push_children =
                |pending: &mut Vec<(usize, usize, bool)>, index: usize, depth: usize| {
                    if let Some(children) = layout.children.get(&Some(nodes[index].id)) {
                        pending.extend(
                            children
                                .iter()
                                .enumerate()
                                .rev()
                                .map(|(order, &child)| (child, depth, order != 0)),
                        );
                    }
                };
            push_children(&mut pending, root, 1);
            while let Some((index, depth, new_lane)) = pending.pop() {
                if new_lane {
                    next_y += row_step;
                }
                let x = origin.x + column_step * depth as f32;
                let mut rect = Rect::from_min_size(pos2(x, next_y), CARD);
                while let Some(block) = occupied
                    .iter()
                    .find(|block| block.expand(CLEARANCE).intersects(rect))
                {
                    next_y = block.bottom() + row_step - CARD.y;
                    rect = Rect::from_min_size(pos2(x, next_y), CARD);
                }
                layout.rects[index] = rect;
                occupied.push(rect);
                push_children(&mut pending, index, depth + 1);
            }
        }
        layout
    }

    fn visible(&self, nodes: &[Node], collapsed: &HashSet<i64>) -> Vec<usize> {
        let mut ordered = Vec::new();
        let mut pending: Vec<_> = self
            .children
            .get(&None)
            .into_iter()
            .flatten()
            .rev()
            .copied()
            .collect();
        while let Some(index) = pending.pop() {
            ordered.push(index);
            let id = nodes[index].id;
            if !collapsed.contains(&id) {
                if let Some(children) = self.children.get(&Some(id)) {
                    pending.extend(children.iter().rev().copied());
                }
            }
        }
        ordered
    }

    fn bounds(&self, visible: &[usize]) -> Rect {
        visible
            .iter()
            .fold(Rect::NOTHING, |bounds, &i| bounds.union(self.rects[i]))
    }
}

pub(super) struct Canvas {
    pub(super) boards: IssueBoards,
    layout: Layout,
    collapsed: HashSet<i64>,
    viewport: Option<Rect>,
    pan: Vec2,
    zoom: f32,
    target: Option<i64>,
    focus_target: Option<i64>,
    fit: bool,
    initial_view: bool,
    zoom_button: Option<f32>,
    dragging_module: Option<i64>,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            boards: IssueBoards::default(),
            layout: Layout::default(),
            collapsed: HashSet::new(),
            viewport: None,
            pan: Vec2::ZERO,
            zoom: 1.,
            target: None,
            focus_target: None,
            fit: false,
            initial_view: true,
            zoom_button: None,
            dragging_module: None,
        }
    }
}

enum Action {
    Select(Option<i64>),
    Position(i64, f32, f32),
}

impl Canvas {
    pub(super) fn relayout(&mut self, nodes: &[Node]) {
        self.layout = Layout::new(nodes, &self.boards);
        self.collapsed
            .retain(|id| self.layout.children.contains_key(&Some(*id)));
    }

    pub(super) fn is_dragging_module(&self) -> bool {
        self.dragging_module.is_some()
    }

    pub(super) fn expand(&mut self, id: i64) {
        self.collapsed.remove(&id);
    }

    pub(super) fn collapse(&mut self, id: i64) {
        if self.layout.children.contains_key(&Some(id)) {
            self.collapsed.insert(id);
        }
    }

    pub(super) fn fit(&mut self) {
        self.fit = true;
    }

    pub(super) fn has_viewport(&self) -> bool {
        self.viewport.is_some()
    }

    pub(super) fn view_state(&self, nodes: &[Node], selected_id: Option<i64>) -> ViewState {
        let visible = self.layout.visible(nodes, &self.collapsed);
        let viewport = self.viewport;
        let on_screen_ids = visible
            .iter()
            .filter(|&&index| {
                viewport.is_some_and(|area| {
                    area.intersects(self.screen_rect(area.min, self.layout.rects[index]))
                })
            })
            .map(|&index| nodes[index].id)
            .collect();
        let mut collapsed_ids: Vec<_> = self.collapsed.iter().copied().collect();
        collapsed_ids.sort_unstable();
        ViewState {
            page: "graph".into(),
            cards: visible
                .iter()
                .filter_map(|&i| {
                    let area = viewport?;
                    let r = self
                        .screen_rect(area.min, self.layout.rects[i])
                        .translate(-area.min.to_vec2());
                    Some(pinode::view_control::Card {
                        id: nodes[i].id,
                        title: nodes[i].title.clone(),
                        bounds: [r.left(), r.top(), r.right(), r.bottom()],
                    })
                })
                .collect(),
            selected_id,
            visible_ids: visible.into_iter().map(|index| nodes[index].id).collect(),
            collapsed_ids,
            on_screen_ids,
            zoom: self.zoom,
            pan: self.pan.into(),
            ..Default::default()
        }
    }

    pub(super) fn reveal(&mut self, id: i64) {
        self.target = Some(id);
    }

    pub(super) fn focus(&mut self, id: i64) {
        self.focus_target = Some(id);
    }

    fn zoom_at(&mut self, point: Vec2, multiple: f32) {
        let old = self.zoom;
        self.zoom = (old * multiple).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = point - (point - self.pan) * (self.zoom / old);
    }

    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        nodes: &mut [Node],
        links: &[(i64, i64)],
        selected: Option<i64>,
        sources: &HashMap<i64, pinode::bootstrap::Module>,
    ) -> Option<Action> {
        let (viewport, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        if self.viewport.is_some_and(|previous| previous != viewport) && self.target.is_none() {
            self.target = selected;
        }
        self.viewport = Some(viewport);
        let paint = ui.painter_at(viewport);
        let t = theme(ui.ctx());
        let mut visible = self.layout.visible(nodes, &self.collapsed);
        let index: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();

        let available = viewport.shrink(20.);
        if std::mem::take(&mut self.initial_view) && !visible.is_empty() {
            let world_view = Rect::from_min_size(Pos2::ZERO, viewport.size()).shrink(20.);
            let mut bounds = self.layout.bounds(&visible);
            if (available.size() / bounds.size()).min_elem() < READABLE_ZOOM {
                self.collapse_branches(nodes);
                visible = self.layout.visible(nodes, &self.collapsed);
                bounds = self.layout.bounds(&visible);
            }
            if !world_view.contains_rect(bounds) {
                let scale = (available.size() / bounds.size()).min_elem();
                if scale >= READABLE_ZOOM {
                    self.fit_to(viewport, bounds, scale);
                    ui.ctx().request_repaint();
                } else if let Some(&first) = visible.first() {
                    self.reveal(nodes[first].id);
                }
            }
        }
        if std::mem::take(&mut self.fit) {
            let bounds = self.layout.bounds(&visible);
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
        if let Some(target) = self
            .focus_target
            .take()
            .and_then(|id| index.get(&id).copied())
        {
            self.zoom = 1.;
            self.pan = viewport.size() * 0.5 - self.layout.rects[target].center().to_vec2();
            ui.ctx().request_repaint();
        }
        if let Some(target) = self.target.take().and_then(|id| index.get(&id).copied()) {
            let card = self.screen_rect(viewport.min, self.layout.rects[target]);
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
        if bg.dragged() {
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

        let anchor = viewport.min + self.pan;
        let screen: Vec<_> = self
            .layout
            .rects
            .iter()
            .map(|&rect| self.screen_rect(viewport.min, rect))
            .collect();
        let mut ancestry = HashSet::new();
        let mut cursor = selected;
        while let Some(i) = cursor.and_then(|id| index.get(&id).copied()) {
            ancestry.insert(nodes[i].id);
            cursor = nodes[i].parent;
        }
        // With a selection, everything outside the selected node's ancestors
        // and its parent's subtree recedes slightly without looking disabled.
        let focus = selected.and_then(|id| index.get(&id)).map(|&i| {
            let mut set = ancestry.clone();
            let parent = nodes[i].parent.unwrap_or(nodes[i].id);
            let mut pending = vec![self.boards.owner(parent).unwrap_or(parent)];
            while let Some(id) = pending.pop() {
                set.insert(id);
                if let Some(children) = self.layout.children.get(&Some(id)) {
                    pending.extend(children.iter().map(|&c| nodes[c].id));
                }
            }
            set
        });
        let dim = |id: i64| focus.as_ref().is_some_and(|set| !set.contains(&id));
        let faded = |dimmed: bool| {
            let mut p = paint.clone();
            if dimmed {
                p.multiply_opacity(0.85);
            }
            p
        };
        let dependencies: Vec<_> = links
            .iter()
            .filter_map(|(from, to)| Some((*index.get(from)?, *index.get(to)?)))
            .collect();
        let module = selected
            .and_then(|id| index.get(&id).copied())
            .filter(|&i| nodes[i].kind == "Module");
        draw_connections(&paint, &screen, &dependencies, module, t, self.zoom);
        let mut edges = Vec::new();
        for &i in &visible {
            if let Some(parent) = nodes[i]
                .parent
                .and_then(|id| index.get(&self.boards.owner(id).unwrap_or(id)).copied())
            {
                let a = screen[parent].right_center();
                let b = screen[i].left_center();
                if viewport.intersects(Rect::from_two_pos(a, b).expand(4.)) {
                    edges.push((parent, i, ancestry.contains(&nodes[i].id)));
                }
            }
        }
        edges.sort_by_key(|&(_, _, on_path)| on_path);
        for &(parent, child, on_path) in &edges {
            let color = if on_path { t.accent } else { t.branch };
            wire(
                &faded(dim(nodes[child].id)),
                screen[parent].right_center(),
                screen[child].left_center(),
                true,
                color,
                self.zoom,
                false,
            );
        }

        let mut action = bg.clicked().then_some(Action::Select(None));
        let mut drag = None;
        let mut toggles = Vec::new();
        for &i in &visible {
            let node = &nodes[i];
            let r = screen[i];
            if !viewport.intersects(r) {
                continue;
            }
            let children = self
                .layout
                .children
                .get(&Some(node.id))
                .map_or(&[][..], Vec::as_slice);
            let count = children.len();
            let toggle =
                Rect::from_center_size(r.right_center(), Vec2::splat((18. * self.zoom).max(16.)));
            let mouse_over_toggle = count != 0 && ui.rect_contains_pointer(toggle);
            let sense = if node.kind == "Module" {
                Sense::click_and_drag()
            } else {
                Sense::click()
            };
            let card = ui.interact(
                r.intersect(viewport),
                ui.id().with(("graph_node", node.id)),
                sense,
            );
            card.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    selected == Some(node.id),
                    format!(
                        "{} · {} · {}",
                        kind_name(&node.kind),
                        node.title,
                        node.status
                    ),
                )
            });
            let branch = (count > 0).then(|| {
                ui.interact(
                    toggle.intersect(viewport),
                    ui.id().with(("graph_branch", node.id)),
                    Sense::click(),
                )
            });
            let is_collapsed = self.collapsed.contains(&node.id);
            let hovered = card.hovered() || mouse_over_toggle;
            let tasks = children
                .iter()
                .filter(|&&c| nodes[c].kind == "Task")
                .count();
            let progress = self.boards.progress(node.id);
            let mut summary = card_summary(node, count, tasks, progress);
            if count == 0
                && progress.1 == 0
                && let Some(source) = sources.get(&node.id)
            {
                summary = if source.file_count == 0 {
                    "来自设计文档".to_string()
                } else {
                    let doc = if source.document.is_some() {
                        "文档 · "
                    } else {
                        ""
                    };
                    format!("{doc}{} 个源码文件", source.file_count)
                };
            }
            if is_collapsed {
                summary.push_str("，已折叠");
            }
            draw_card(
                &faded(dim(node.id)),
                r,
                node,
                t,
                self.zoom,
                selected == Some(node.id),
                hovered,
                &summary,
            );
            focus_ring(ui, &card);
            if count > 0 {
                toggles.push((i, is_collapsed || hovered, is_collapsed));
            }
            if let Some(response) = branch {
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        if is_collapsed {
                            "展开子节点"
                        } else {
                            "折叠子节点"
                        },
                    )
                });
                focus_ring(ui, &response);
                if response.clicked() {
                    if is_collapsed {
                        self.expand(node.id);
                    } else {
                        self.collapse(node.id);
                    }
                    action = None;
                    ui.ctx().request_repaint();
                }
                response.on_hover_text(if is_collapsed {
                    "展开子节点"
                } else {
                    "折叠子节点"
                });
            }
            if card.clicked() && !mouse_over_toggle {
                action = Some(Action::Select(Some(node.id)));
            }
            if card.double_clicked() && !mouse_over_toggle {
                self.focus_target = Some(node.id);
            }
            if card.has_focus()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F))
            {
                self.focus_target = Some(node.id);
            }
            if card.has_focus()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                card.surrender_focus();
                action = Some(Action::Select(None));
            }
            if card.dragged_by(egui::PointerButton::Primary) && node.kind == "Module" {
                drag = Some((i, card.drag_delta() / self.zoom));
            }
            if !mouse_over_toggle {
                card.on_hover_text(format!(
                    "{} · #{}\n{}\n{}\n双击聚焦 · F 回到可读大小",
                    kind_name(&node.kind),
                    node.id,
                    node.title,
                    if node.kind == "Module" {
                        &summary
                    } else {
                        &node.status
                    }
                ));
            }
        }
        // Ports sit above the cards; a node's output port turns into its
        // fold button while hovered or collapsed.
        for &(parent, child, on_path) in &edges {
            let color = if on_path { t.accent } else { t.branch };
            port(
                &faded(dim(nodes[child].id)),
                screen[child].left_center(),
                t,
                color,
                self.zoom,
            );
            if !toggles.iter().any(|&(i, button, _)| i == parent && button) {
                port(
                    &faded(dim(nodes[parent].id)),
                    screen[parent].right_center(),
                    t,
                    color,
                    self.zoom,
                );
            }
        }
        for (i, button, collapsed) in toggles {
            if !button {
                continue;
            }
            let p = faded(dim(nodes[i].id));
            let center = screen[i].right_center();
            p.circle(
                center,
                (9. * self.zoom).max(7.),
                t.well,
                Stroke::new(1.0f32, t.wire),
            );
            glyph(
                &p,
                center,
                if collapsed { icon::PLUS } else { icon::MINUS },
                (12. * self.zoom).max(10.),
                t.fg,
                false,
            );
        }
        if let Some((i, delta)) = drag {
            nodes[i].x += delta.x;
            nodes[i].y += delta.y;
            self.dragging_module = Some(nodes[i].id);
            self.relayout(nodes);
            ui.ctx().request_repaint();
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            if let Some(id) = self.dragging_module.take() {
                if let Some(&i) = index.get(&id) {
                    action = Some(Action::Position(id, nodes[i].x, nodes[i].y));
                }
            }
        }
        if nodes.is_empty() {
            paint.text(
                anchor + vec2(32., 56.) * self.zoom,
                Align2::LEFT_TOP,
                "新建模块后，任务和执行分支会出现在这里。",
                FontId::proportional(15.),
                t.fg,
            );
        }
        action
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

    fn collapse_branches(&mut self, nodes: &[Node]) {
        self.collapsed = nodes
            .iter()
            .filter(|n| n.parent.is_none() && self.layout.children.contains_key(&Some(n.id)))
            .map(|n| n.id)
            .collect();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_card(
    paint: &egui::Painter,
    r: Rect,
    node: &Node,
    t: &Theme,
    zoom: f32,
    selected: bool,
    hovered: bool,
    summary: &str,
) {
    let fill = if selected {
        t.sel
    } else if hovered {
        t.hover
    } else {
        t.card
    };
    paint.rect(
        r,
        (5. * zoom).round() as u8,
        fill,
        Stroke::new(1.0_f32, if selected { t.accent } else { t.groove }),
        egui::StrokeKind::Inside,
    );
    let clipped = paint.with_clip_rect(paint.clip_rect().intersect(r.shrink(1.)));
    // Overview cards are a different composition, not tiny versions of the
    // reading card. Keep one legible line, then hide text at map scale.
    if zoom < 0.90 {
        let center = r.center().y;
        let dot = pos2(r.left() + 10., center);
        status_dot(&clipped, dot, t, &node.status, 3.);
        if r.width() >= 76. {
            line(
                &clipped,
                pos2(r.left() + 20., center),
                &node.title,
                FontId::proportional(12.),
                t.strong,
                r.width() - 30.,
            );
        } else if r.width() >= 46. && r.height() >= 17. {
            line(
                &clipped,
                pos2(r.left() + 18., center),
                &format!("#{}", node.id),
                FontId::proportional(11.),
                t.fg,
                r.width() - 24.,
            );
        }
        return;
    }
    let at = |x, y| r.min + vec2(x, y) * zoom;
    let symbol = match node.kind.as_str() {
        "Module" => icon::CUBE,
        "Task" => icon::CHECK_SQUARE,
        _ => icon::CHAT_TEXT,
    };
    glyph(&clipped, at(16., 17.), symbol, 16. * zoom, t.fg2, false);
    let size = 13. * zoom;
    line(
        &clipped,
        at(30., 17.),
        &node.title,
        if node.kind == "Module" {
            title_font(size)
        } else {
            FontId::proportional(size)
        },
        t.strong,
        r.width() - 42. * zoom,
    );
    let id = clipped.text(
        r.right_top() + vec2(-10., 35.) * zoom,
        Align2::RIGHT_CENTER,
        format!("#{}", node.id),
        FontId::proportional((12. * zoom).max(12.)),
        t.fg3,
    );
    let (left, text) = if node.kind == "Turn" {
        status_dot(&clipped, at(33., 35.), t, &node.status, 3.5 * zoom);
        (at(41., 35.), node.status.as_str())
    } else {
        (at(30., 35.), summary)
    };
    line(
        &clipped,
        left,
        text,
        FontId::proportional((12. * zoom).max(12.)),
        t.fg2,
        id.left() - left.x - 6. * zoom,
    );
}

impl App {
    pub(super) fn graph_workspace(&mut self, ui: &mut egui::Ui) {
        let t = theme(ui.ctx());
        let well = ui.max_rect();
        ui.painter().rect(
            well,
            6,
            t.well,
            Stroke::new(1.0_f32, t.groove),
            egui::StrokeKind::Inside,
        );
        let header = Rect::from_min_size(well.min, vec2(well.width(), PANEL_HEADER));
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(header.shrink2(vec2(10., 0.))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(title(t, "分支画布", 12.)).on_hover_ui(|ui| {
                        let [modules, tasks, turns] = ["Module", "Task", "Turn"].map(|kind| {
                            self.nodes
                                .iter()
                                .filter(|n| {
                                    n.kind == kind && self.canvas.boards.owner(n.id).is_none()
                                })
                                .count()
                        });
                        ui.label(format!("{modules} 模块 · {tasks} 任务 · {turns} 轮"));
                        ui.label("双击节点聚焦 · 拖动空白平移 · 滚轮缩放");
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.canvas_tools(ui);
                    });
                });
            },
        );
        ui.painter().hline(
            header.x_range(),
            header.bottom(),
            Stroke::new(1.0_f32, t.groove),
        );
        let content = Rect::from_min_max(pos2(well.left(), header.bottom() + 1.), well.max);
        let has_composer = self.composer_target().is_some();
        let dock = if has_composer {
            self.composer_height.min(content.height() * 0.65) + 24.
        } else {
            0.
        };
        let graph = Rect::from_min_max(
            content.min,
            pos2(
                content.right(),
                (content.bottom() - dock).max(content.top() + 80.),
            ),
        );
        let action = ui
            .scope_builder(egui::UiBuilder::new().max_rect(graph), |ui| {
                self.canvas.draw(
                    ui,
                    &mut self.nodes,
                    &self.links,
                    self.selected,
                    &self.sources,
                )
            })
            .inner;
        match action {
            Some(Action::Select(id)) => {
                self.choose(id);
                ui.ctx().request_repaint();
            }
            Some(Action::Position(id, x, y)) => {
                let result = self.p().and_then(|p| p.position(id, x, y));
                self.report(result);
            }
            None => {}
        }
        self.composer(ui.ctx(), content);
    }

    fn canvas_tools(&mut self, ui: &mut egui::Ui) {
        let t = theme(ui.ctx());
        ui.spacing_mut().item_spacing.x = 2.;
        if icon_button_with(ui, icon::MINUS, "缩小", 26., false).clicked() {
            self.canvas.zoom_button = Some(1. / 1.25);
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
            .on_hover_text("恢复 100% 大小")
            .clicked()
        {
            self.canvas.zoom_button = Some(1. / self.canvas.zoom);
        }
        if icon_button_with(ui, icon::PLUS, "放大", 26., false).clicked() {
            self.canvas.zoom_button = Some(1.25);
        }
        ui.add_space(8.);
        if icon_button_with(ui, icon::CORNERS_OUT, "总览全部节点", 26., false).clicked() {
            self.canvas.fit();
        }
        if ui
            .add_enabled_ui(self.selected.is_some(), |ui| {
                icon_button_with(
                    ui,
                    icon::CROSSHAIR_SIMPLE,
                    "聚焦选中节点 · Ctrl+0",
                    26.,
                    false,
                )
            })
            .inner
            .clicked()
        {
            if let Some(id) = self.selected {
                self.canvas.focus(id);
            }
        }
        ui.menu_button(RichText::new(icon::DOTS_THREE).size(16.), |ui| {
            if ui.button("展开全部分支").clicked() {
                self.canvas.collapsed.clear();
                self.canvas.fit();
                ui.close_menu();
            }
            if ui.button("折叠全部分支").clicked() {
                self.canvas.collapse_branches(&self.nodes);
                self.canvas.fit();
                ui.close_menu();
            }
            ui.separator();
            ui.label(
                RichText::new("双击节点聚焦 · Esc 取消选择")
                    .size(12.)
                    .color(t.fg2),
            );
        });
    }
}

fn card_summary(node: &Node, count: usize, tasks: usize, (done, total): (usize, usize)) -> String {
    match node.kind.as_str() {
        "Module" if total > 0 => format!("Issue · 已交付 {done}/{total}"),
        "Module" => format!("{count} 个任务"),
        "Task" if tasks > 0 => format!("{tasks} 个子任务"),
        _ => format!("{count} 轮"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_card_shows_release_state() {
        use pinode::cycle::{Plan, Spec, State, Version};
        let nodes = [
            node(1, None, 0., 0.),
            node(2, Some(1), 0., 0.),
            node(3, Some(1), 0., 0.),
            node(4, Some(2), 0., 0.),
        ];
        let mut plan = Plan {
            versions: vec![Version {
                id: 7,
                node: 1,
                issue: Some(2),
                state: State::Reviewing,
                spec: Spec {
                    module: "Node 1".into(),
                    goal: "Node 2".into(),
                    test: "test".into(),
                    review: true,
                },
                history: vec![],
                note: String::new(),
                evidence: String::new(),
            }],
        };
        let mut canvas = Canvas {
            boards: plan.issue_boards(),
            ..Default::default()
        };
        canvas.relayout(&nodes);
        assert_eq!(canvas.view_state(&nodes, Some(1)).visible_ids, [1, 3, 4]);
        assert_eq!(canvas.layout.rects[2].top(), canvas.layout.rects[0].top());
        assert_eq!(canvas.boards.groups(1)[0].state.label(), "待体验");
        assert_eq!(
            card_summary(&nodes[0], 2, 2, canvas.boards.progress(1)),
            "Issue · 已交付 0/1"
        );
        assert_eq!(card_summary(&nodes[2], 2, 0, (0, 0)), "2 轮");
        canvas.collapse(1);
        assert_eq!(canvas.view_state(&nodes, None).visible_ids, [1]);
        canvas.expand(1);
        plan.versions[0].state = State::Delivered;
        canvas.boards = plan.issue_boards();
        canvas.relayout(&nodes);
        assert_eq!(
            card_summary(&nodes[0], 2, 2, canvas.boards.progress(1)),
            "Issue · 已交付 1/1"
        );
        assert_eq!(canvas.view_state(&nodes, None).visible_ids, [1, 3, 4]);
        canvas.relayout(&nodes[..2]);
        canvas.collapse(1);
        assert!(canvas.collapsed.is_empty());
    }

    fn node(id: i64, parent: Option<i64>, x: f32, y: f32) -> Node {
        Node {
            id,
            parent,
            kind: if parent.is_none() { "Module" } else { "Task" }.into(),
            title: format!("Node {id}"),
            x,
            y,
            base: String::new(),
            snapshot: String::new(),
            status: String::new(),
            route: String::new(),
            reply: String::new(),
            decision: String::new(),
            decision_scope: DecisionScope::Task,
        }
    }

    #[test]
    fn branches_clear_saved_module_positions_and_sibling_subtrees() {
        let nodes = [
            node(1, None, 32., 56.),
            node(2, None, 248., 56.),
            node(3, Some(1), 32., 56.),
            node(4, Some(1), 32., 56.),
            node(5, Some(3), 32., 56.),
            node(6, Some(3), 32., 56.),
            node(7, Some(4), 32., 56.),
            node(8, Some(2), 32., 56.),
        ];
        let layout = Layout::new(&nodes, &IssueBoards::default());
        assert_eq!(layout.rects[0].min, pos2(32., 56.));
        assert_eq!(layout.rects[1].min, pos2(248., 56.));
        for (i, a) in layout.rects.iter().enumerate() {
            for b in layout.rects.iter().skip(i + 1) {
                assert!(!a.intersects(*b));
            }
        }
        assert!(layout.rects[3].top() > layout.rects[5].bottom());
        assert!(layout.rects[6].top() > layout.rects[5].bottom());
        let collapsed = HashSet::from([3]);
        assert_eq!(layout.visible(&nodes, &collapsed), [0, 2, 3, 6, 1, 7]);
        assert_eq!(
            layout.visible(&nodes, &HashSet::new()),
            [0, 2, 4, 5, 3, 6, 1, 7]
        );
    }

    #[test]
    fn vertical_dependencies_render_with_bounded_geometry() {
        let ctx = egui::Context::default();
        let frame = ctx.run(egui::RawInput::default(), |ctx| {
            let cards = [
                Rect::from_min_size(pos2(32., 56.), CARD),
                Rect::from_min_size(pos2(32., 164.), CARD),
            ];
            draw_connections(
                &ctx.debug_painter(),
                &cards,
                &[(0, 1)],
                Some(0),
                theme(ctx),
                1.,
            );
        });
        assert!((2..32).contains(&frame.shapes.len()));
    }

    #[test]
    fn reports_rendered_view_after_branch_changes_reveal_and_fit() {
        let mut nodes = [
            node(1, None, 32., 56.),
            node(2, Some(1), 32., 56.),
            node(3, None, 1000., 56.),
        ];
        let mut canvas = Canvas {
            initial_view: false,
            ..Canvas::default()
        };
        canvas.relayout(&nodes);
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut render = |canvas: &mut Canvas, selected| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(760., 420.))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        canvas.draw(ui, &mut nodes, &[], selected, &HashMap::new());
                    });
                },
            );
            canvas.view_state(&nodes, selected)
        };

        canvas.collapse(1);
        let before = render(&mut canvas, None);
        assert_eq!(before.visible_ids, [1, 3]);
        assert_eq!(
            before.cards.iter().map(|c| c.id).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(
            before
                .cards
                .iter()
                .all(|c| c.bounds[2] > c.bounds[0] && c.bounds[3] > c.bounds[1])
        );
        assert_eq!(before.on_screen_ids, [1]);
        assert_eq!(before.collapsed_ids, [1]);

        canvas.reveal(3);
        let focused = render(&mut canvas, Some(3));
        assert_eq!(focused.selected_id, Some(3));
        assert!(focused.on_screen_ids.contains(&3));
        assert_eq!(focused.zoom, before.zoom);
        assert_ne!(focused.pan, before.pan);

        canvas.expand(1);
        canvas.fit();
        let fitted = render(&mut canvas, Some(3));
        assert_eq!(fitted.visible_ids, [1, 2, 3]);
        assert_eq!(fitted.on_screen_ids, fitted.visible_ids);
        assert!(fitted.collapsed_ids.is_empty());
        assert!(fitted.zoom < focused.zoom);

        canvas.focus(2);
        let reading = render(&mut canvas, Some(2));
        assert_eq!(reading.zoom, 1.);
        assert!(reading.on_screen_ids.contains(&2));
    }

    #[test]
    fn selected_card_stays_inside_viewport_when_details_or_composer_resize() {
        let mut nodes = [node(1, None, 850., 450.)];
        let mut canvas = Canvas {
            initial_view: false,
            ..Default::default()
        };
        canvas.relayout(&nodes);
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        canvas.focus(1);
        for size in [
            vec2(1000., 650.),
            vec2(500., 300.),
            vec2(380., 180.),
            vec2(900., 500.),
        ] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        canvas.draw(ui, &mut nodes, &[], Some(1), &HashMap::new());
                    });
                },
            );
            let viewport = canvas.viewport.unwrap();
            assert!(
                viewport.contains_rect(canvas.screen_rect(viewport.min, canvas.layout.rects[0]))
            );
            assert_eq!(canvas.zoom, 1.);
        }
    }
}
