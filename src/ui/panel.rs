//! The workflow panel: the workflow, run history and shared nodes, docked
//! beside the conversation, filling the window, or closed.

use super::sidebar::{group_header, run_row};
use super::*;
use egui::{Sense, Ui};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PanelTab {
    #[default]
    Workflow,
    Runs,
    Roles,
}

/// Which page of the chosen node is shown.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Detail {
    Process,
    Definition,
}

/// How the panel is shown, kept across restarts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Layout {
    pub open: bool,
    /// Covering the conversation.
    pub max: bool,
    pub tab: PanelTab,
    /// Width while docked.
    pub width: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            open: true,
            max: false,
            tab: PanelTab::Workflow,
            width: PANEL_WIDTH,
        }
    }
}

const LAYOUT_SETTING: &str = "ui-layout.json";

impl Layout {
    pub(super) fn load(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join(LAYOUT_SETTING))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        Ok(std::fs::write(
            dir.join(LAYOUT_SETTING),
            serde_json::to_string(self)?,
        )?)
    }

    /// Brings `tab` into view, docked or full as it was.
    pub(super) fn show(&mut self, tab: PanelTab) {
        self.open = true;
        self.tab = tab;
    }
}

impl App {
    /// The panel beside the conversation, resized by its left edge.
    pub(super) fn docked_panel(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        let max = (ctx.available_rect().width() - CHAT_MIN).max(PANEL_MIN);
        let width = self.layout.width.clamp(PANEL_MIN, max);
        egui::SidePanel::right("workflow_panel")
            .exact_width(width)
            .resizable(false)
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 1,
                right: 5,
                top: 0,
                bottom: 5,
            }))
            .show_separator_line(false)
            .show(ctx, |ui| {
                self.panel_contents(ui);
                let edge = ui.max_rect().expand2(vec2(1., 0.));
                let handle =
                    Rect::from_x_y_ranges(edge.left() - 3.0..=edge.left() + 3., edge.y_range());
                let drag = ui
                    .interact(handle, ui.id().with("panel_resize"), Sense::drag())
                    .on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
                if drag.dragged() {
                    self.layout.width = (width - drag.drag_delta().x).clamp(PANEL_MIN, max);
                }
            });
    }

    pub(super) fn panel_contents(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let outline = ui.max_rect();
        ui.spacing_mut().item_spacing.y = 0.;
        self.panel_header(ui);
        ui.spacing_mut().item_spacing.y = 4.;
        match self.layout.tab {
            PanelTab::Workflow => self.workflow_tab(ui),
            PanelTab::Runs => self.runs_tab(ui),
            PanelTab::Roles => self.roles_tab(ui),
        }
        // Drawn last: the page's own fills reach the edges.
        ui.painter().rect_stroke(
            outline,
            6,
            Stroke::new(1.0_f32, t.groove),
            egui::StrokeKind::Inside,
        );
    }

    fn panel_header(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let (header, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), PANEL_HEADER), Sense::hover());
        ui.painter().hline(
            header.x_range(),
            header.bottom(),
            Stroke::new(1.0_f32, t.groove),
        );
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(header.shrink2(vec2(6., 0.))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    for (tab, name) in [
                        (PanelTab::Workflow, "工作流"),
                        (PanelTab::Runs, "运行记录"),
                        (PanelTab::Roles, "共享节点"),
                    ] {
                        if tab_button(ui, self.layout.tab == tab, name, None) {
                            self.layout.tab = tab;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button_with(ui, icon::X, "收起面板 · Ctrl+J", 26., false).clicked()
                        {
                            self.layout.open = false;
                        }
                        let (glyph, tip) = if self.layout.max {
                            (icon::ARROWS_IN_SIMPLE, "停靠到对话右侧")
                        } else {
                            (icon::ARROWS_OUT_SIMPLE, "占满主区")
                        };
                        if icon_button_with(ui, glyph, tip, 26., false).clicked() {
                            self.layout.max = !self.layout.max;
                        }
                    });
                });
            },
        );
    }

    fn workflow_tab(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let (row, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), PANEL_HEADER), Sense::hover());
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(row.shrink2(vec2(6., 0.))),
            |ui| self.workflow_picker(ui),
        );
        // A proposal not yet saved has nothing to inspect or edit.
        let editable = self.work.dir.is_some();
        let chosen =
            editable && (self.canvas.selected_edge.is_some() || self.canvas.selected.is_some());
        // A docked panel cannot hold a node or a wire and the new-run box both.
        let composer = self.layout.max || !chosen;
        if chosen || editable && self.work.run_id.is_some() {
            let area = ui.available_size();
            let groove = egui::Frame::new().inner_margin(egui::Margin::same(1));
            if self.layout.max {
                egui::SidePanel::right("node_detail_side")
                    .resizable(true)
                    .default_width(360.)
                    .width_range(PANEL_MIN..=(area.x - CHAT_MIN).max(PANEL_MIN))
                    .frame(groove)
                    .show_inside(ui, |ui| self.detail_area(ui));
            } else {
                // A run keeps its own height: it needs room for what the node
                // did and asks, the definition for its form.
                let id = if self.work.run_id.is_some() {
                    "run_detail"
                } else {
                    "node_detail"
                };
                // The new-run box floats over the graph, which needs room too.
                let canvas = if composer { 340. } else { 150. };
                egui::TopBottomPanel::bottom(id)
                    .resizable(true)
                    .default_height(area.y * 0.58)
                    .height_range(120.0..=(area.y - canvas).max(120.))
                    .frame(groove.fill(t.shell))
                    .show_inside(ui, |ui| self.detail_area(ui));
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin::same(1)))
            .show_inside(ui, |ui| self.graph_workspace(ui, composer));
    }

    fn detail_area(&mut self, ui: &mut Ui) {
        ui.set_min_size(ui.available_size());
        match self.canvas.selected_edge.clone() {
            Some(edge) => self.edge_editor(ui, edge),
            None => self.node_detail(ui),
        }
    }

    /// Chooses what the canvas shows: a definition or one of its runs.
    fn workflow_picker(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            let (mut reload, mut anchor) = (false, None);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                reload = icon_button_with(ui, icon::ARROWS_CLOCKWISE, "重新读取工作流", 26., false)
                    .clicked();
                self.edit_tools(ui);
                anchor = Some(ui.available_width());
            });
            if reload {
                let result = self.rescan();
                self.report(result);
            }
            let width = anchor.unwrap_or_default().max(96.);
            let left = ui.max_rect().left_center();
            let rect = Rect::from_min_size(left - vec2(0., 12.), vec2(width - 4., 24.));
            let label = if self.work.preview.is_some() {
                format!("预览 · {}", self.work.title())
            } else {
                self.work.title()
            };
            let response = dropdown(ui, rect, "workflow_picker", icon::FLOW_ARROW, &label)
                .on_hover_text("切换工作流或运行");
            let popup = ui.id().with("workflow_menu");
            if response.clicked() {
                ui.memory_mut(|m| m.toggle_popup(popup));
            }
            egui::popup_below_widget(
                ui,
                popup,
                &response,
                egui::PopupCloseBehavior::CloseOnClickOutside,
                |ui| {
                    ui.set_width(rect.width().max(260.) - 12.);
                    egui::ScrollArea::vertical()
                        .max_height(360.)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.;
                            if self.workflow_menu(ui) {
                                ui.memory_mut(|m| m.close_popup());
                            }
                        });
                },
            );
        });
    }

    /// Returns whether something was chosen.
    fn workflow_menu(&mut self, ui: &mut Ui) -> bool {
        let mut workflow = None;
        let mut run = None;
        if row(
            ui,
            false,
            Lead::Icon(icon::FILE_PLUS),
            "新建空白工作流",
            None,
            &[],
        )
        .clicked()
        {
            self.editors.new_workflow = Some(roles::NewWorkflowDialog {
                name: String::new(),
                model: weft::flow::DEFAULT_MODEL.into(),
                effort: weft::effort::default_for("auto", weft::flow::DEFAULT_MODEL).into(),
            });
            return true;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if row(
            ui,
            false,
            Lead::Icon(icon::FOLDER_OPEN),
            "打开共享工作流",
            None,
            &[],
        )
        .clicked()
            // The system dialog would take focus, so commands skip it.
            && !super::view_control::automated(ui.ctx())
        {
            workflow = rfd::FileDialog::new()
                .set_title("选择含 workflow.json 的目录")
                .pick_folder();
        }
        group_header(ui, "工作流", None);
        for entry in &self.work.definitions {
            let active = self.work.dir.as_ref() == Some(&entry.path) && self.work.run_id.is_none();
            let lead = if entry.error.is_some() {
                Lead::Status("中断")
            } else {
                Lead::Icon(icon::FLOW_ARROW)
            };
            let tip = entry
                .error
                .clone()
                .unwrap_or_else(|| entry.path.display().to_string());
            if row(ui, active, lead, &entry.name, None, &[])
                .on_hover_text(tip)
                .clicked()
            {
                workflow = Some(entry.path.clone());
            }
        }
        if !self.work.runs.is_empty() {
            group_header(ui, "运行", None);
        }
        for item in &self.work.runs {
            if run_row(ui, item, self.work.run_id == Some(item.id), false).clicked() {
                run = Some(item.id);
            }
        }
        if let Some(id) = run {
            let result = self.show_run(id);
            self.report(result);
            true
        } else if let Some(path) = workflow {
            let result = self.load_workflow(path, None);
            self.report(result);
            true
        } else {
            false
        }
    }

    fn runs_tab(&mut self, ui: &mut Ui) {
        let mut pick = None;
        list(ui, "runs", |ui| {
            for item in &self.work.runs {
                if run_row(ui, item, self.work.run_id == Some(item.id), false).clicked() {
                    pick = Some(item.id);
                }
            }
            if self.work.runs.is_empty() {
                ui.weak("暂无运行");
            }
        });
        if let Some(id) = pick {
            let result = self.open_run(id);
            self.report(result);
        }
    }

    /// Shows a run on the canvas, opening the panel if needed.
    pub(super) fn open_run(&mut self, id: i64) -> Result<()> {
        self.layout.show(PanelTab::Workflow);
        self.show_run(id)
    }

    fn roles_tab(&mut self, ui: &mut Ui) {
        if self.editors.role_draft.is_some() {
            self.role_editor_panel(ui);
            return;
        }
        let mut pick = None;
        let mut new = false;
        list(ui, "roles", |ui| {
            new = row(ui, false, Lead::Icon(icon::PLUS), "新建共享节点", None, &[]).clicked();
            for entry in &self.work.roles {
                let used = if entry.used_by.is_empty() {
                    "暂未被工作流引用".to_owned()
                } else {
                    let uses = entry
                        .used_by
                        .iter()
                        .map(|u| format!("{}#{}", u.workflow, u.node))
                        .collect::<Vec<_>>();
                    format!("引用：{}", uses.join("、"))
                };
                let tip = format!(
                    "{}@{} · {}\n{}\n{}",
                    entry.id, entry.version, entry.title, entry.summary, used
                );
                let version = format!("v{}", entry.version);
                if row(
                    ui,
                    false,
                    Lead::Icon(icon::CUBE),
                    &entry.title,
                    Some(&version),
                    &[],
                )
                .on_hover_text(tip)
                .clicked()
                {
                    pick = Some(entry.id.clone());
                }
            }
            if self.work.roles.is_empty() {
                ui.weak("暂无共享节点");
            }
        });
        if new {
            self.open_new_role_editor();
        } else if let Some(id) = pick {
            let result = self.open_role_editor(&id);
            self.report(result);
        }
    }
}

/// A panel page that is one scrolling list.
fn list(ui: &mut Ui, id: &str, contents: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(6, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.;
                    contents(ui);
                });
        });
}

#[cfg(test)]
mod tests {
    use super::super::chat::Current;
    use super::super::probe::Probe;
    use super::*;
    use weft::flow::{self, Scope};

    /// A window on a project holding the repository's development workflow.
    fn fixture() -> Result<(tempfile::TempDir, egui::Context, App)> {
        let repo = tempfile::tempdir()?;
        sys::git(repo.path(), &["init"])?;
        flow::Workflow::load(Path::new("workflows/weft-dev"))?
            .save(&repo.path().join("workflows/weft-dev"))?;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let app = App::new(&cc, Some(repo.path().into()));
        Ok((repo, ctx, app))
    }

    #[test]
    fn layout_is_kept_and_the_panel_docks_fills_and_closes() -> Result<()> {
        let (_repo, ctx, mut app) = fixture()?;
        assert_eq!(app.layout, Layout::default());
        let mut ui = Probe::new(&ctx);
        let conversation = app.chat.current.clone();
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                ui.size = size;
                for (open, max) in [(true, false), (true, true), (false, false)] {
                    for tab in [PanelTab::Workflow, PanelTab::Runs, PanelTab::Roles] {
                        app.layout = Layout {
                            open,
                            max,
                            tab,
                            ..Default::default()
                        };
                        app.canvas.selected = None;
                        app.choose_node("approve", false)?;
                        ui.settle(&mut app);
                        let labels = ui.labels();
                        assert_eq!(ui.shows("发送"), !(open && max), "{labels:?}");
                        assert_eq!(ui.shows("运行记录"), open, "{labels:?}");
                        let canvas = open && tab == PanelTab::Workflow;
                        assert_eq!(ui.shows("就此节点对话"), canvas, "{labels:?}");
                        assert_eq!(app.chat.current, conversation);
                        assert_eq!(Layout::load(&app.layout_dir()?), app.layout);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn clicks_choose_a_node_talk_about_it_and_arrange_the_panel() -> Result<()> {
        let (_repo, ctx, mut app) = fixture()?;
        let mut ui = Probe::new(&ctx);
        ui.settle(&mut app);
        let conversation = app.chat.current.clone();
        assert!(app.canvas.selected.is_none());

        // Choosing a node on the canvas leaves the conversation alone.
        let nodes = &app.work.view.as_ref().unwrap().workflow.nodes;
        let titles: Vec<(String, String)> = nodes
            .iter()
            .map(|n| (n.id.clone(), n.title.clone()))
            .collect();
        let at = ui.find(|text, _| titles.iter().any(|(_, title)| text == title));
        ui.click(&mut app, at);
        let node = titles[app.canvas.selected.expect("点中节点")].0.clone();
        assert_eq!(app.chat.current, conversation);

        let at = ui.find(|text, _| text.contains("就此节点对话"));
        ui.click(&mut app, at);
        assert!(
            matches!(&app.chat.current, Some(Current::Draft(Scope::Node { node_id, .. })) if *node_id == node),
            "{:?}",
            app.chat.current
        );

        // The panel's own buttons, told apart from the window's by their row.
        let header = ui.find(|text, _| text == "运行记录").y;
        let button = |ui: &Probe, glyph: &str| {
            ui.find(|text, at| text == glyph && (at.y - header).abs() < 6.)
        };
        let at = button(&ui, icon::ARROWS_OUT_SIMPLE);
        ui.click(&mut app, at);
        let chat = |ui: &Probe| ui.shows("提问或描述");
        assert!(app.layout.max && !chat(&ui));
        let at = button(&ui, icon::ARROWS_IN_SIMPLE);
        ui.click(&mut app, at);
        assert!(!app.layout.max && chat(&ui));
        let at = button(&ui, icon::X);
        ui.click(&mut app, at);
        assert!(!app.layout.open && !ui.shows("运行记录"));
        Ok(())
    }
}
