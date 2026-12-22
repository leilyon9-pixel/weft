use super::*;
use egui::{Align2, FontId, Sense, Vec2, pos2};
use weft::flow::Kind;
use weft::view_control::ViewState;
use std::collections::HashSet;

const MIN_ZOOM: f32 = 0.16;
const READABLE_ZOOM: f32 = 0.60;
const MAX_ZOOM: f32 = 1.90;

use weft::flow::{self, Step, WorkflowView};
use std::collections::HashMap;
const ROW: f32 = 86.;
struct Link {
    from: usize,
    to: usize,
    items: Vec<String>,
}

struct ReturnLink {
    from: usize,
    to: usize,
    used: u64,
    max: u64,
    items: Vec<String>,
}

struct Card {
    id: String,
    title: String,
    kind: Kind,
    status: String,
    caption: String,
    activity: String,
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

pub(super) struct Canvas {
    cards: Vec<Card>,
    links: Vec<Link>,
    returns: Vec<ReturnLink>,
    glide: Option<(usize, f64, Vec2, f32)>,
    clicked: bool,
    pub(super) selected: Option<usize>,
    pub(super) selected_edge: Option<SelectedEdge>,
    pub(super) connect_from: Option<usize>,
    pub(super) pending_connect: Option<(String, String)>,
    viewport: Option<Rect>,
    /// The node the conversation on show is about.
    pub(super) talking: Option<String>,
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
            glide: None,
            clicked: false,
            selected: None,
            selected_edge: None,
            connect_from: None,
            pending_connect: None,
            viewport: None,
            talking: None,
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
                Kind::Human => "人工审批".into(),
            };
            canvas.cards.push(Card {
                id: node.id.clone(),
                title: node.title.clone(),
                kind: node.kind,
                caption,
                activity: String::new(),
                status: "未运行".into(),
                origin: Pos2::ZERO,
            });
        }
        for (row, layer) in layers.iter().enumerate() {
            for (column, &index) in layer.iter().enumerate() {
                let x = (column as f32 - (layer.len() - 1) as f32 / 2.) * (CARD.x + 52.);
                canvas.cards[index].origin = pos2(x, row as f32 * ROW);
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
                    items: edge.items.clone(),
                });
            } else {
                canvas.links.push(Link {
                    from,
                    to,
                    items: edge.items.clone(),
                });
            }
        }
        canvas.fit = true;
        canvas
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
        self.pan = old.pan;
        self.zoom = old.zoom;
        self.fit = false;
        self.initial_view = false;
    }

    fn bounds(&self) -> Rect {
        let mut r = self
            .cards
            .iter()
            .fold(Rect::NOTHING, |r, c| r.union(c.rect()));
        let skips = self
            .links
            .iter()
            .filter(|link| self.cards[link.to].origin.y - self.cards[link.from].origin.y > ROW)
            .count();
        if skips > 0 {
            r.min.x -= 22. + skips as f32 * 13.;
        }
        if !self.returns.is_empty() {
            r.max.x += 100. + self.returns.len() as f32 * 14.;
            r.min.y -= 22.;
            r.max.y += 22.;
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

    fn draw(&mut self, ui: &mut egui::Ui) {
        self.clicked = false;
        let selected = self.selected;
        let (viewport, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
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
        let mut hit_edges: Vec<(SelectedEdge, Vec<Pos2>)> = Vec::new();
        let mut lane = 0;
        let z = self.zoom;
        let world = screen.iter().fold(Rect::NOTHING, |r, c| r.union(*c));
        for link in &self.links {
            let (src, dst) = (link.from, link.to);
            let from = screen[src].center_bottom();
            let to = screen[dst].center_top();
            let edge_key = SelectedEdge {
                from: self.cards[src].id.clone(),
                to: self.cards[dst].id.clone(),
                back: false,
            };
            let is_selected_edge = self.selected_edge.as_ref() == Some(&edge_key);
            let dimmed = !is_selected_edge && (dim(src) || dim(dst));
            let direct = is_selected_edge || selected.is_some_and(|i| i == src || i == dst);
            let color = if is_selected_edge || (selected.is_some() && !dimmed) {
                t.accent
            } else {
                t.branch
            };
            let p = faded(dimmed);
            let width_scale = if is_selected_edge { z * 1.7 } else { z };
            let (label_at, pts) = if self.cards[dst].origin.y - self.cards[src].origin.y > ROW {
                let x = world.left() - (22. + 13. * lane as f32) * z;
                let pad = (10. + (lane % 4) as f32 * 4.) * z;
                lane += 1;
                let pts = routed_points(from, to, x, pad);
                routed(&p, from, to, x, pad, color, width_scale, false);
                (pos2(x - 4. * z, (from.y + to.y) * 0.5), pts)
            } else {
                wire(&p, from, to, false, color, width_scale, false);
                (
                    pos2((from.x + to.x) * 0.5 + 6. * z, (from.y + to.y) * 0.5),
                    vec![from, to],
                )
            };
            hit_edges.push((edge_key, pts));
            if direct && z >= 0.65 && !link.items.is_empty() {
                let align = if self.cards[dst].origin.y - self.cards[src].origin.y > ROW {
                    Align2::RIGHT_CENTER
                } else {
                    Align2::LEFT_CENTER
                };
                p.text(
                    label_at,
                    align,
                    link.items.join(" · "),
                    FontId::proportional((10.5 * z).clamp(9.5, 13.)),
                    if is_selected_edge { t.accent } else { t.fg2 },
                );
            }
            ports.push((from, to, dimmed, color));
        }
        for (i, edge) in self.returns.iter().enumerate() {
            let a = screen[edge.from];
            let b = screen[edge.to];
            let edge_key = SelectedEdge {
                from: self.cards[edge.from].id.clone(),
                to: self.cards[edge.to].id.clone(),
                back: true,
            };
            let is_selected_edge = self.selected_edge.as_ref() == Some(&edge_key);
            let dimmed = !is_selected_edge && (dim(edge.from) || dim(edge.to));
            let p = faded(dimmed);
            let color = if is_selected_edge || (selected.is_some() && !dimmed) {
                t.accent
            } else {
                t.wire
            };
            let x = world.right() + (22. + 14. * i as f32) * z;
            let offset = vec2(CARD.x * 0.27 * z, 0.);
            let from = a.center_bottom() + offset;
            let to = b.center_top() + offset;
            let pad = (12. + 4. * (i % 3) as f32) * z;
            hit_edges.push((edge_key, routed_points(from, to, x, pad)));
            routed(
                &p,
                from,
                to,
                x,
                pad,
                color,
                if is_selected_edge { z * 1.7 } else { z },
                true,
            );
            let base = to - vec2(0., 8.) * z;
            let wing = vec2(4., 0.) * z;
            p.add(egui::Shape::convex_polygon(
                vec![to, base + wing, base - wing],
                color,
                Stroke::NONE,
            ));
            if z >= 0.47 {
                let at = pos2(
                    world.right() + (22. + 14. * self.returns.len() as f32) * z,
                    a.center().y,
                );
                let detail = if (is_selected_edge
                    || selected.is_some_and(|s| s == edge.from || s == edge.to))
                    && !edge.items.is_empty()
                {
                    format!("已用 {}/{} · {}", edge.used, edge.max, edge.items.join("、"))
                } else {
                    format!("已用 {}/{}", edge.used, edge.max)
                };
                p.text(
                    at,
                    Align2::LEFT_CENTER,
                    detail,
                    FontId::proportional((11. * z).clamp(10., 14.)),
                    if is_selected_edge {
                        t.accent
                    } else if edge.used > 0 {
                        t.run
                    } else {
                        t.fg2
                    },
                );
            }
        }
        if let Some(src_idx) = self.connect_from
            && let Some(src_rect) = screen.get(src_idx)
            && let Some(cursor) = ui.input(|i| i.pointer.hover_pos())
        {
            let start = src_rect.center_bottom();
            paint.extend(egui::Shape::dashed_line(
                &[start, cursor],
                Stroke::new((1.8 * z).max(1.5), t.accent),
                5. * z,
                4. * z,
            ));
        }
        if bg.clicked() {
            self.connect_from = None;
            let mut picked_edge = None;
            if let Some(pos) = bg.interact_pointer_pos() {
                let mut best = 10.0_f32;
                for (edge, pts) in &hit_edges {
                    let d = dist_to_polyline(pos, pts);
                    if d < best {
                        best = d;
                        picked_edge = Some(edge.clone());
                    }
                }
            }
            self.selected = None;
            self.selected_edge = picked_edge;
        }
        let mut focus = None;
        for (i, node) in self.cards.iter().enumerate() {
            let r = screen[i];
            if !viewport.intersects(r) {
                continue;
            }
            let card = ui.interact(
                r.intersect(viewport),
                ui.id().with(("graph_node", &node.id)),
                Sense::click(),
            );
            let talking = self.talking.as_deref() == Some(node.id.as_str());
            card.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    selected == Some(i),
                    format!(
                        "{} · {} · {}{}",
                        kind_name(node.kind),
                        node.title,
                        node.status,
                        if talking { " · 正在讨论" } else { "" }
                    ),
                )
            });
            draw_card(
                &faded(dim(i)),
                r,
                node,
                t,
                self.zoom,
                selected == Some(i) || self.connect_from == Some(i),
                card.hovered(),
                talking,
            );
            focus_ring(ui, &card);
            if card.clicked() {
                if let Some(src_idx) = self.connect_from.take() {
                    if src_idx != i {
                        self.pending_connect =
                            Some((self.cards[src_idx].id.clone(), node.id.clone()));
                    }
                } else {
                    self.clicked = true;
                    self.selected = Some(i);
                    self.selected_edge = None;
                }
            }
            if card.double_clicked()
                || (card.has_focus()
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F)))
            {
                focus = Some(i);
                ui.ctx().request_repaint();
            }
            card.on_hover_text(format!(
                "{} · {}\n{}\n{}\n双击聚焦 · F 回到可读大小",
                kind_name(node.kind),
                node.id,
                node.title,
                format!("{} · {} {}", node.status, node.caption, node.activity)
            ));
        }
        if let Some(i) = focus {
            self.smooth_focus(i);
        }
        for (from, to, dimmed, color) in ports {
            let painter = faded(dimmed);
            port(&painter, from, t, color, self.zoom);
            port(&painter, to, t, color, self.zoom);
        }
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

fn routed_points(from: Pos2, to: Pos2, x: f32, pad: f32) -> Vec<Pos2> {
    let y1 = from.y + pad;
    let y2 = to.y - pad;
    vec![
        from,
        pos2(from.x, y1),
        pos2(x, y1),
        pos2(x, y2),
        pos2(to.x, y2),
        to,
    ]
}

fn dist_to_polyline(p: Pos2, pts: &[Pos2]) -> f32 {
    pts.windows(2)
        .map(|seg| dist_to_segment(p, seg[0], seg[1]))
        .fold(f32::INFINITY, f32::min)
}

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-6 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

#[allow(clippy::too_many_arguments)]
fn routed(
    p: &egui::Painter,
    from: Pos2,
    to: Pos2,
    x: f32,
    pad: f32,
    color: egui::Color32,
    z: f32,
    dashed: bool,
) {
    let y1 = from.y + pad;
    let y2 = to.y - pad;
    let path = [
        from,
        pos2(from.x, y1),
        pos2(x, y1),
        pos2(x, y2),
        pos2(to.x, y2),
        to,
    ];
    let stroke = Stroke::new((1.35 * z).max(1.), color);
    if dashed {
        p.extend(egui::Shape::dashed_line(&path, stroke, 4. * z, 4. * z));
    } else {
        p.add(egui::Shape::line(path.to_vec(), stroke));
    }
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
    // Room the mark of the node under discussion takes from the title.
    let mark = |center: Pos2, size: f32| {
        if talking {
            glyph(&clipped, center, icon::CHAT_CIRCLE, size, t.accent, false);
            size + 4.
        } else {
            0.
        }
    };
    // Overview cards are a different composition, not tiny versions of the
    // reading card. Keep one legible line, then hide text at map scale.
    if zoom < 0.90 {
        let center = r.center().y;
        let dot = pos2(r.left() + 10., center);
        status_dot(&clipped, dot, t, &node.status, 3.);
        let taken = mark(pos2(r.right() - 10., center), 11.);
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
                r.width() - 24.,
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
        &format!("{} · {}", node.status, info),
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
        let header = Rect::from_min_size(well.min, vec2(well.width(), PANEL_HEADER));
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(header.shrink2(vec2(10., 0.))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(title(
                        t,
                        if self.work.preview.is_some() {
                            "工作流预览"
                        } else {
                            "工作流画布"
                        },
                        12.,
                    ))
                    .on_hover_ui(|ui| {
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
        ui.scope_builder(egui::UiBuilder::new().max_rect(graph), |ui| {
            self.canvas.draw(ui);
        });
        if let Some((from, to)) = self.canvas.pending_connect.take() {
            let default_out = self
                .work
                .view
                .as_ref()
                .and_then(|v| v.workflow.node_outputs(&from).ok())
                .and_then(|outs| outs.into_iter().next())
                .unwrap_or_default();
            self.editors.connect = Some(roles::ConnectDialog {
                from,
                to,
                mode: roles::ConnectMode::Data,
                output: default_out,
                slot: String::new(),
                max: 2,
                send: Vec::new(),
            });
            ui.ctx().request_repaint();
        }
        if self.canvas.selected_edge != prev_edge && self.canvas.selected_edge.is_some() {
            self.work.follow = false;
            self.editors.role_draft = None;
            ui.ctx().request_repaint();
        }
        if self.canvas.selected != previous || self.canvas.clicked {
            self.work.follow = false;
            self.editors.role_draft = None;
            let result = self.sync_inspector();
            self.report(result);
            ui.ctx().request_repaint();
        }
        let busy = self.job.is_some() || self.work.busy();
        let requirement = self.composer.as_mut().filter(|_| composer);
        if let Some(composer) = requirement
            && composer.show(ui.ctx(), content, busy)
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
            .add_enabled_ui(self.canvas.selected.is_some(), |ui| {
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
            self.canvas.focus_selected();
        }
        ui.menu_button(RichText::new(icon::DOTS_THREE).size(16.), |ui| {
            ui.label(
                RichText::new("双击节点聚焦 · Esc 取消选择")
                    .size(12.)
                    .color(t.fg2),
            );
        });
    }

    /// Connecting and adding nodes, for a definition that can be edited.
    /// Laid out from the right.
    pub(super) fn edit_tools(&mut self, ui: &mut egui::Ui) {
        if self.work.dir.is_none() || self.work.run_id.is_some() {
            return;
        }
        if button(ui, "+ 节点", ButtonKind::Ghost)
            .on_hover_text("自由新建节点或从共享节点库组合加入当前工作流")
            .clicked()
        {
            let default_read = self
                .canvas
                .selected_id()
                .and_then(|id| {
                    self.work
                        .view
                        .as_ref()?
                        .workflow
                        .node_outputs(id)
                        .ok()?
                        .into_iter()
                        .next()
                        .map(|out| format!("{id}.{out}"))
                })
                .or_else(|| Some("run.requirement".into()));
            self.editors.new_node = Some(roles::NewNodeDialog::inline(default_read));
        }
        let connecting = self.canvas.connect_from.is_some();
        if ui
            .add_enabled_ui(self.canvas.selected.is_some() || connecting, |ui| {
                button(
                    ui,
                    if connecting { "取消连线" } else { "连线" },
                    if connecting {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                )
            })
            .inner
            .on_hover_text("从当前选中节点发起连线，点击目标节点选择传递产出或失败回边")
            .clicked()
        {
            if connecting {
                self.canvas.connect_from = None;
            } else {
                self.canvas.connect_from = self.canvas.selected;
                self.status = "连线模式：点击画布中的目标节点建立连线，按 Esc 取消".into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_wire_renders_with_bounded_geometry() {
        let ctx = egui::Context::default();
        let frame = ctx.run(egui::RawInput::default(), |ctx| {
            let from = pos2(140., 120.);
            let to = pos2(140., 228.);
            wire(&ctx.debug_painter(), from, to, false, theme(ctx).branch, 1., true);
        });
        assert!((2..32).contains(&frame.shapes.len()));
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
            items: Vec::new(),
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
        let review_from_approve = app.canvas.links.iter().find(|link| {
            app.canvas.cards[link.from].id == "approve" && app.canvas.cards[link.to].id == "review"
        });
        assert_eq!(
            review_from_approve.map(|link| link.items.as_slice()),
            Some(&["constraints".to_owned()][..])
        );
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
                    assert!(labels.iter().any(|s| s == "已用 0/5"), "{labels:?}");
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
        assert!(labels.iter().any(|s| s == "通过并继续"), "{labels:?}");
        assert!(labels.iter().any(|s| s == "打回"));
        let conversation = app.chat.current.clone();
        app.choose_node("check", true)?;
        assert_eq!(app.chat.current, conversation);
        app.page = panel::Detail::Process;
        let labels = render_app(&mut app, &ctx, vec2(1180., 760.));
        assert!(labels.iter().any(|s| s == "查看命令日志"), "{labels:?}");
        assert!(labels.iter().any(|s| s == "从此节点重跑"));
        assert_eq!(app.work.inspect.count, 4);
        app.work.poll_at = None;
        engine.rerun(1, "check", &|_| {})?;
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
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut canvas = Canvas::default();
        for (id, x) in [("plan", 0.), ("check", 850.)] {
            canvas.cards.push(Card {
                id: id.into(),
                title: id.into(),
                kind: Kind::Command,
                status: "未运行".into(),
                caption: String::new(),
                activity: String::new(),
                origin: pos2(x, 32.),
            });
        }
        canvas.links.push(Link {
            from: 0,
            to: 1,
            items: Vec::new(),
        });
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

    #[test]
    fn shared_role_library_edge_editor_and_new_node_modal_render_in_both_themes() -> Result<()> {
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
            // 1. Shared role editor view
            app.open_role_editor("independent-review")?;
            run_frame(&mut app, palette);
            assert!(app.editors.role_draft.is_some());
            app.editors.role_draft = None;

            // 2. Canvas selected edge editor view (both solid and dashed back edge)
            app.canvas.selected = None;
            app.layout.tab = panel::PanelTab::Workflow;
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

            // 3. New node modal (inline + shared role composition)
            app.editors.new_node = Some(roles::NewNodeDialog::inline(Some("plan.plan".into())));
            run_frame(&mut app, palette);
            app.editors.new_node = None;

            // 4. Single-node trial comparison workbench window
            app.trial.open = true;
            app.trial.report = Some(serde_json::json!({
                "baseline": {"passed": false, "outputs": {"verdict": "fail", "report": "旧版漏检"}},
                "trial": {"passed": true, "failure_layer": null, "reason": "", "outputs": {"verdict": "pass", "report": "新版通过"}},
                "comparison": {"same_verdict": false}
            }));
            run_frame(&mut app, palette);
            app.trial.open = false;
            app.trial.report = None;
        }
        Ok(())
    }
}
