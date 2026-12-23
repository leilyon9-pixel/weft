use weft::flow::background;
mod canvas;
mod chat;
#[cfg(windows)]
mod chrome;
mod composer;
mod design;
mod edit;
mod gallery;
mod inspector;
mod markdown;
mod models;
mod panel;
mod plan;
mod progress;
#[cfg(test)]
mod probe;
mod route;
mod sidebar;
mod snapshot;
mod timeline;
mod title_bar;
mod view_control;
mod welcome;
mod workspace;
use anyhow::Result;
use canvas::Canvas;
use design::*;
use markdown::prose_block;
use eframe::egui::{self, Pos2, Rect, RichText, Stroke, vec2};
use weft::{sys, view_control::Server};
use std::path::{Path, PathBuf};

const THEME_SETTING: &str = "ui-theme.txt";

fn load_setting(name: &str) -> Option<String> {
    let dir = sys::data_dir().ok()?;
    Some(
        std::fs::read_to_string(dir.join(name))
            .ok()?
            .trim()
            .to_owned(),
    )
}

fn save_setting(name: &str, value: &str) -> Result<()> {
    let dir = sys::data_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(std::fs::write(dir.join(name), value)?)
}

pub struct App {
    project: Option<PathBuf>,
    recent: Vec<PathBuf>,
    db: Option<weft::flow::Flow>,
    #[cfg(test)]
    _isolated: tempfile::TempDir,
    work: workspace::Workspace,
    chat: chat::Panel,
    /// The commands executing runs, each with its run's number; one that is
    /// starting a run has none. The newest of those is the pending start.
    jobs: Vec<(Option<i64>, background::Job)>,
    stop_job: Option<background::Job>,
    view_control: Option<Server>,
    automation: view_control::Automation,
    path: String,
    opening: bool,
    open_error: Option<String>,
    connections: title_bar::Connections,
    model_lists: models::ModelLists,
    canvas: Canvas,
    composer: Option<composer::Composer>,
    show_left: bool,
    layout: panel::Layout,
    /// The layout as last written to disk.
    saved_layout: panel::Layout,
    status: String,
    /// Whether the panel was open when `status` was last worked out for it.
    status_open: bool,
    last_error: Option<String>,
    /// A title and monospace text being read in a window.
    detail: Option<(String, String)>,
    /// Thumbnails of pictures and the large view of them.
    gallery: gallery::Gallery,
    /// A title and Markdown being read in a window.
    document: Option<(String, String)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Self {
        #[cfg(windows)]
        chrome::round_window(cc);
        let ctx = &cc.egui_ctx;
        // Names and values of the controls, for `snapshot`.
        ctx.enable_accesskit();
        install_fonts(ctx);
        apply_theme(
            ctx,
            find_theme(&load_setting(THEME_SETTING).unwrap_or_default()),
        );
        let recent: Vec<PathBuf> = load_setting("recent.json")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        #[cfg(not(test))]
        let db = weft::flow::Flow::open();
        #[cfg(test)]
        let isolated = tempfile::tempdir().unwrap();
        #[cfg(test)]
        let db = weft::flow::Flow::open_in(isolated.path().into());
        let db_error = db.as_ref().err().map(|e| format!("{e:#}"));
        let mut app = Self {
            db: db.ok(),
            #[cfg(test)]
            _isolated: isolated,
            recent,
            work: Default::default(),
            chat: Default::default(),
            jobs: Vec::new(),
            stop_job: None,
            project: None,
            view_control: None,
            automation: Default::default(),
            path: String::new(),
            opening: false,
            open_error: None,
            connections: Default::default(),
            model_lists: Default::default(),
            canvas: Canvas::default(),
            composer: None,
            show_left: true,
            layout: Default::default(),
            saved_layout: Default::default(),
            status: "未加载工作流".into(),
            status_open: false,
            last_error: None,
            detail: None,
            gallery: Default::default(),
            document: None,
        };
        if let Ok(dir) = app.layout_dir() {
            app.layout = panel::Layout::load(&dir);
            app.saved_layout = app.layout.clone();
            app.status_open = app.layout.open;
        }
        if let Some(path) = start {
            if let Err(error) = app.open(&path) {
                app.opening = true;
                app.open_error = Some(format!("{error:#}"));
            }
        } else {
            let opened = std::env::current_dir()
                .ok()
                .is_some_and(|path| app.open(&path).is_ok());
            if !opened {
                app.opening = true;
            }
        }
        if db_error.is_some() {
            app.last_error = db_error;
        }
        app
    }

    /// Marks this as a test window, which never takes focus.
    pub fn in_background(mut self) -> Self {
        self.automation.background = true;
        self
    }

    fn layout_dir(&self) -> Result<PathBuf> {
        #[cfg(not(test))]
        let dir = sys::data_dir()?;
        #[cfg(test)]
        let dir = self._isolated.path().to_owned();
        Ok(dir)
    }

    fn open(&mut self, path: &Path) -> Result<()> {
        self.open_at(path, None)
    }

    /// Opens a project at the given conversation, or the one it last used.
    fn open_at(&mut self, path: &Path, conversation: Option<i64>) -> Result<()> {
        let root = sys::git_root(path)?;
        let mut workspace = workspace::Workspace::default();
        if let Some(db) = &self.db {
            workspace.reload_runs(db, &root)?;
        }
        workspace.definitions = weft::flow::discover(&root)?;
        workspace.roles = weft::flow::discover_roles(&root)?;
        if self.project.as_ref() != Some(&root) {
            self.view_control = None;
            self.view_control = Server::start(&root).ok();
        }
        self.settle_typing();
        self.canvas = Canvas::default();
        self.composer = None;
        self.work = workspace;
        self.detail = None;
        self.document = None;
        self.path = root.display().to_string();
        self.project = Some(root.clone());
        self.status = "对话建图 · 确认后保存到工程".into();
        let active = self
            .work
            .runs
            .iter()
            .find(|r| r.status == weft::flow::RunStatus::Running)
            .map(|r| r.id);
        // Before the canvas: a run or saved workflow replaces the preview of a
        // pending proposal, which the conversation can bring back.
        match conversation {
            Some(id) => self.open_chat(chat::Current::Saved(id))?,
            None => self.open_latest_chat(),
        }
        if let Some(id) = active {
            self.show_run(id)?;
        } else if let Some(w) = self.work.definitions.iter().find(|w| w.error.is_none()) {
            self.load_workflow(w.path.clone(), None)?;
        }
        self.recent.retain(|p| p != &root);
        self.recent.insert(0, root);
        self.recent.truncate(8);
        if !cfg!(test) {
            save_setting("recent.json", &serde_json::to_string(&self.recent)?)?;
        }
        self.open_error = None;
        self.last_error = None;
        self.opening = false;
        Ok(())
    }

    fn toggle_sidebar(&mut self) {
        self.show_left = !self.show_left;
    }
    fn report(&mut self, r: Result<()>) {
        if let Err(e) = r {
            self.status = format!("{e:#}");
            self.last_error = Some(self.status.clone());
        }
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        egui::TopBottomPanel::bottom("status")
            .exact_height(STATUS_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(t.shell)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    let small = |text: String| RichText::new(text).size(12.).color(t.fg);
                    ui.add(egui::Label::new(small(self.status.clone())).truncate())
                        .on_hover_text(&self.status);
                });
            });
    }
}
impl eframe::App for App {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        self.automation.input(raw);
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive_view_command(ctx);
        self.draw(ctx);
        self.drive_view_command(ctx);
    }
}

impl App {
    fn draw(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        chrome::resize_border(ctx);
        if self.connections.poll() {
            self.model_lists = Default::default();
            self.chat.signed_in(&self.connections);
        }
        let result = self.chat.poll(ctx, self.db.as_ref(), !self.layout.covers_chat());
        self.report(result);
        let polled = self.poll_workspace(ctx);
        self.report(polled);
        let listed = self.refresh_chats(ctx);
        self.report(listed);
        let synced = self.sync_chat();
        self.chat.error = synced.err().map(|e| format!("{e:#}"));
        self.title_bar(ctx, !self.opening);
        if let Some(message) = self.last_error.clone() {
            egui::TopBottomPanel::top("error_notice")
                .frame(
                    egui::Frame::new()
                        .fill(theme(ctx).well)
                        .inner_margin(egui::Margin::symmetric(12, 6)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon::WARNING_CIRCLE).color(theme(ctx).fail));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, icon::X, "关闭错误提示").clicked() {
                                self.last_error = None;
                            }
                            if button(ui, "查看详情", ButtonKind::Secondary).clicked() {
                                self.detail = Some(("操作未完成".into(), message.clone()));
                            }
                            // Next to the icon, however wide the window is.
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(first_line(&message)).truncate())
                                    .on_hover_text(&message);
                            });
                        });
                    });
                });
        }
        if self.opening {
            self.welcome(ctx);
            return;
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::B,
            ))
        }) {
            self.toggle_sidebar();
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::J,
            ))
        }) {
            self.layout.open = !self.layout.open;
        }

        self.gallery.close_on_escape(ctx);
        self.stop_on_escape(ctx);
        if !ctx.wants_keyboard_input() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                // Escape in the title box gives up what was typed there.
                && self.work.typing.take().is_none()
                && !self.canvas.cancel_drag()
            {
                self.canvas.selected = None;
                self.canvas.selected_edge = None;
                self.canvas.connect_from = None;
                self.work.change_open = false;
                self.work.follow = false;
                self.work.inspect = Default::default();
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0)) {
                self.canvas.focus_selected();
            }
            // Only with the canvas in front: nothing is changed out of sight.
            if self.layout.open {
                self.editing_keys(ctx);
            }
        }
        // With the canvas out, the run is described there.
        if self.status_open != self.layout.open {
            self.status_open = self.layout.open;
            self.update_status();
        }
        self.status_bar(ctx);
        if self.show_left {
            self.sidebar(ctx);
        }
        let full = self.layout.open && self.layout.max;
        if self.layout.open && !full {
            self.docked_panel(ctx);
        }
        let t = theme(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 4,
                right: 4,
                top: 0,
                bottom: 5,
            }))
            .show(ctx, |ui| {
                if full {
                    self.panel_contents(ui);
                } else {
                    self.chat_panel(ui);
                }
            });
        // Not on every step of a resize.
        if self.layout != self.saved_layout && !ctx.input(|i| i.pointer.any_down()) {
            let saved = self
                .layout_dir()
                .and_then(|dir| self.layout.save(&dir));
            self.saved_layout = self.layout.clone();
            self.report(saved);
        }
        // A title box that was not drawn has nothing left to take.
        if ctx.input(|i| i.viewport().close_requested()) || !self.layout.open {
            self.settle_typing();
        }
        self.delete_modal(ctx);
        reader(ctx, &mut self.document, egui::ScrollArea::vertical(), |ui, body| {
            prose_block(ui, "document", body)
        });
        reader(ctx, &mut self.detail, egui::ScrollArea::both(), monospace);
        self.gallery.show(ctx);
    }
}

/// A window over the workspace showing one text in full until it is closed.
fn reader(
    ctx: &egui::Context,
    open: &mut Option<(String, String)>,
    scroll: egui::ScrollArea,
    show: impl FnOnce(&mut egui::Ui, &str),
) {
    let Some((heading, body)) = open else { return };
    let mut shown = true;
    egui::Window::new(heading.as_str())
        .open(&mut shown)
        .default_size([560., 460.])
        .show(ctx, |ui| scroll.show(ui, |ui| show(ui, body)));
    if !shown {
        *open = None;
    }
}

/// Logs, arguments and diffs as they are; a diff is colored by what it adds
/// and removes.
fn monospace(ui: &mut egui::Ui, text: &str) {
    let t = theme(ui.ctx());
    let diff = text.starts_with("diff --git") || text.lines().any(|l| l.starts_with("@@ "));
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    for line in text.split_inclusive('\n') {
        let color = match line.as_bytes().first() {
            Some(b'+') if diff && !line.starts_with("+++") => t.ok,
            Some(b'-') if diff && !line.starts_with("---") => t.fail,
            _ => t.fg,
        };
        job.append(line, 0., egui::TextFormat::simple(font.clone(), color));
    }
    ui.add(egui::Label::new(job).selectable(true));
}
