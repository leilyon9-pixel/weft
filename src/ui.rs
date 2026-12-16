mod canvas;
#[cfg(windows)]
mod chrome;
mod composer;
mod design;
mod inspector;
mod releases;
mod sidebar;
mod title_bar;
mod tool_settings;
mod view_control;
mod welcome;
use crate::{
    project::{self, DecisionScope, Node, Project, TurnContext, git},
    runner::{self, Route},
};
use anyhow::{Context, Result, ensure};
use canvas::Canvas;
use design::*;
use eframe::egui::{self, Pos2, Rect, RichText, Stroke, vec2};
use pinode::bootstrap;
use rusqlite::params;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const PROJECT_REFRESH_INTERVAL: Duration = Duration::from_millis(400);
const FONT_SETTING: &str = "ui-font.txt";
const THEME_SETTING: &str = "ui-theme.txt";

fn load_setting(name: &str) -> Option<String> {
    let dir = project::data_dir().ok()?;
    Some(
        std::fs::read_to_string(dir.join(name))
            .ok()?
            .trim()
            .to_owned(),
    )
}

fn save_setting(name: &str, value: &str) -> Result<()> {
    let dir = project::data_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(std::fs::write(dir.join(name), value)?)
}

/// Right sidebar pages.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    Board,
    Detail,
    Process,
    Context,
}

struct Job {
    id: i64,
    started: Instant,
    interactive: Receiver<runner::acp::Event>,
    permission: Option<runner::acp::Permission>,
    reply: String,
    events: Receiver<String>,
    done: Receiver<Result<(String, String)>>,
    pending_events: Vec<String>,
    result: Option<Result<(String, String)>>,
    cancel: Arc<AtomicBool>,
}
pub struct App {
    releases: releases::Panel,
    scan: Option<(bool, Receiver<Result<bootstrap::Graph>>)>,
    sources: std::collections::HashMap<i64, bootstrap::Module>,
    project: Option<Project>,
    view_control: Option<pinode::view_control::Server>,
    data_version: i64,
    next_project_refresh: Instant,
    #[cfg(windows)]
    next_runtime_refresh: Instant,
    nodes: Vec<Node>,
    links: Vec<(i64, i64)>,
    canvas: Canvas,
    pinned_parent: Option<i64>,
    connection_status: Option<(std::time::Instant, Result<(), String>)>,
    tools: tool_settings::ToolSettings,
    pi_tool: Option<Route>,
    selected: Option<i64>,
    focused_issue: Option<i64>,
    scroll_to_issue: bool,
    path: String,
    font: String,
    opening: bool,
    open_error: Option<String>,
    title: String,
    creating_module: bool,
    composer_height: f32,
    prompt: String,
    decision: String,
    decision_scope: DecisionScope,
    route: Route,
    model: String,
    status: String,
    last_error: Option<String>,
    detail: Option<(String, String)>,
    turn_context: Option<(i64, TurnContext)>,
    events: Option<(i64, Vec<String>)>,
    show_left: bool,
    show_right: bool,
    recent_open: bool,
    tab: Tab,
    job: Option<Job>,
    compare: Option<i64>,
    closing: bool,
    link_to: Option<i64>,
}
impl Drop for App {
    fn drop(&mut self) {
        self.releases.cancel();
        self.view_control = None;
        if let Some(j) = &self.job {
            j.cancel.store(true, Ordering::Relaxed)
        }
    }
}
impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Self {
        #[cfg(windows)]
        chrome::round_window(cc);
        let font = load_setting(FONT_SETTING)
            .map(|f| {
                if f == "Maple Mono" {
                    "Maple Mono NF CN".into()
                } else {
                    f
                }
            })
            .filter(|f| CODE_FONTS.contains(&f.as_str()))
            .unwrap_or_else(|| CODE_FONTS[0].into());
        install_fonts(&cc.egui_ctx, &font);
        apply_theme(
            &cc.egui_ctx,
            find_theme(&load_setting(THEME_SETTING).unwrap_or_default()),
        );
        let mut s = Self {
            releases: Default::default(),
            scan: None,
            sources: Default::default(),
            project: None,
            view_control: None,
            data_version: 0,
            next_project_refresh: Instant::now(),
            #[cfg(windows)]
            next_runtime_refresh: Instant::now(),
            nodes: vec![],
            links: vec![],
            canvas: Canvas::default(),
            pinned_parent: None,
            connection_status: None,
            tools: Default::default(),
            pi_tool: None,
            selected: None,
            focused_issue: None,
            scroll_to_issue: false,
            path: String::new(),
            font,
            opening: false,
            open_error: None,
            title: String::new(),
            creating_module: false,
            composer_height: 170.,
            prompt: String::new(),
            decision: String::new(),
            decision_scope: DecisionScope::Task,
            route: Route::default(),
            model: runner::GPT_MODEL.into(),
            status: String::new(),
            last_error: None,
            detail: None,
            turn_context: None,
            events: None,
            show_left: true,
            show_right: false,
            recent_open: true,
            tab: Tab::Detail,
            job: None,
            compare: None,
            link_to: None,
            closing: false,
        };
        let startup = start.map(Ok).unwrap_or_else(|| {
            if let Ok(saved) =
                std::fs::read_to_string(project::data_dir()?.join("last-project.txt"))
            {
                let p = PathBuf::from(saved);
                if p.is_dir() {
                    return Ok(p);
                }
            }
            project::demo()
        });
        if let Err(e) = startup.and_then(|p| {
            s.path = p.display().to_string();
            s.open(&p)
        }) {
            s.open_error = Some(e.to_string());
            s.opening = true;
        }
        s
    }
    fn p(&self) -> Result<&Project> {
        self.project.as_ref().context("请先打开工程")
    }
    fn open(&mut self, path: &Path) -> Result<()> {
        ensure!(
            self.job.is_none() && !self.releases.busy(),
            "请等待本轮结束"
        );
        if self.project.as_ref().is_none_or(|p| p.root != path) {
            let p = Project::open(path)?;
            self.path = p.root.to_string_lossy().to_string();
            std::fs::write(project::data_dir()?.join("last-project.txt"), &self.path)?;
            self.view_control = pinode::view_control::Server::start(&p.root).ok();
            self.project = Some(p);
            self.scan = None;
            self.releases = Default::default();
            self.canvas = Canvas::default();
            self.pinned_parent = None;
            self.pi_tool = None;
            self.compare = None;
            self.title.clear();
            self.prompt.clear();
            self.selected = None;
            self.tab = Tab::Detail;
            self.focused_issue = None;
            self.creating_module = false;
            self.decision.clear();
            self.decision_scope = DecisionScope::Task;
            self.detail = None;
            self.turn_context = None;
            self.events = None;
            self.link_to = None;
        }
        self.reload()?;
        self.open_error = None;
        self.last_error = None;
        self.opening = false;
        self.status.clear();
        if self.nodes.is_empty() && self.scan.is_none() {
            self.scan_project(false);
        }
        Ok(())
    }
    fn scan_project(&mut self, extend: bool) {
        if self.scan.is_some() {
            return;
        }
        let Some(p) = &self.project else { return };
        let root = p.root.clone();
        let (tx, rx) = mpsc::channel();
        self.scan = Some((extend, rx));
        self.status = "正在读取设计文档和代码，生成工程图…".into();
        thread::spawn(move || {
            let _ = tx.send(bootstrap::scan(&root));
        });
    }
    fn poll_scan(&mut self, ctx: &egui::Context) -> Result<()> {
        let Some((extend, rx)) = &self.scan else {
            return Ok(());
        };
        let extend = *extend;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return Ok(());
            }
            Err(_) => Err(anyhow::anyhow!("扫描已中断，可在工程导航中重试")),
        };
        self.scan = None;
        let graph = result?;
        let added = bootstrap::apply(self.p()?, &graph, extend)?;
        self.reload()?;
        if added.modules > 0 {
            self.canvas.fit();
        }
        self.status = graph.description(&added);
        Ok(())
    }
    fn reload(&mut self) -> Result<()> {
        let project = self.p()?;
        let version = project.data_version()?;
        let transaction = project.db.unchecked_transaction()?;
        let nodes = project.nodes()?;
        let sources = bootstrap::reports(project)?;
        let plan = pinode::cycle::Plan::load(project)?;
        let links = transaction
            .prepare("SELECT src,dst FROM links")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        transaction.commit()?;
        let refresh_decision = self.node(self.selected).is_some_and(|node| {
            self.decision == node.decision && self.decision_scope == node.decision_scope
        });
        self.nodes = nodes;
        self.sources = sources;
        self.canvas.boards = plan.issue_boards();
        self.releases.plan = plan;
        self.links = links;
        self.data_version = version;
        self.events = None;
        self.canvas.relayout(&self.nodes);
        if refresh_decision
            && let Some((scope, decision)) = self
                .node(self.selected)
                .map(|node| (node.decision_scope, node.decision.clone()))
        {
            self.decision_scope = scope;
            self.decision = decision;
        }
        Ok(())
    }
    fn refresh_project(&mut self, ctx: &egui::Context) -> Result<()> {
        let Some(project) = &self.project else {
            return Ok(());
        };
        let now = Instant::now();
        if now >= self.next_project_refresh {
            self.next_project_refresh = now + PROJECT_REFRESH_INTERVAL;
            ctx.request_repaint_after(PROJECT_REFRESH_INTERVAL);
            if !self.canvas.is_dragging_module()
                && (project.recover_interrupted()? || project.data_version()? != self.data_version)
            {
                self.reload()?;
            }
        } else {
            ctx.request_repaint_after(self.next_project_refresh - now);
        }
        Ok(())
    }
    fn node(&self, id: Option<i64>) -> Option<&Node> {
        self.nodes.iter().find(|n| Some(n.id) == id)
    }
    fn choose(&mut self, id: Option<i64>) {
        self.creating_module = false;
        self.show_right = id.is_some();
        self.focused_issue = None;
        self.scroll_to_issue = false;
        if self.node(id).is_some_and(|n| n.kind == "Module") {
            self.tab = Tab::Board;
        } else if self.tab == Tab::Board {
            self.tab = Tab::Detail;
        }
        if self.selected == id {
            return;
        }
        self.selected = id;
        self.decision_scope = self
            .node(id)
            .map_or(DecisionScope::Task, |n| n.decision_scope);
        self.decision = self
            .node(id)
            .map(|n| n.decision.clone())
            .unwrap_or_default();
        self.detail = None;
        self.link_to = None;
    }
    fn show_node(&mut self, requested: i64) {
        let owner = self.canvas.boards.owner(requested);
        let id = owner.unwrap_or(requested);
        let mut parent = self.node(Some(id)).and_then(|n| n.parent);
        while let Some(ancestor) = parent {
            self.canvas.expand(ancestor);
            parent = self.node(parent).and_then(|n| n.parent);
        }
        self.choose(Some(id));
        if owner.is_some() {
            self.focused_issue = Some(requested);
            self.scroll_to_issue = true;
        }
        self.canvas.reveal(id);
    }
    /// Opens the right sidebar on a turn's execution timeline.
    fn reveal_turn(&mut self, id: i64) {
        self.show_right = true;
        self.tab = Tab::Process;
        self.show_node(id);
    }
    fn new_module(&mut self, ctx: &egui::Context) {
        self.choose(None);
        self.creating_module = true;
        self.title.clear();
        self.show_right = true;
        self.tab = Tab::Detail;
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("module_name")));
    }
    fn toggle_sidebar(&mut self) {
        self.show_left = !self.show_left;
    }
    fn add(&mut self, parent: Option<&Node>) -> Result<()> {
        let id = self.p()?.add(parent, &self.title)?;
        self.title.clear();
        self.reload()?;
        self.show_node(id);
        Ok(())
    }
    fn workdir(&self, id: i64) -> Result<PathBuf> {
        Ok(self.p()?.runs.join(id.to_string()))
    }
    fn open_workdir(&self, id: i64) -> Result<()> {
        project::command(if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(windows) {
            "explorer.exe"
        } else {
            "xdg-open"
        })
        .arg(self.workdir(id)?)
        .spawn()?;
        Ok(())
    }
    fn begin(&mut self, n: &Node) -> Result<()> {
        ensure!(self.job.is_none(), "已有任务运行中");
        if self.route == Route::PiChatGpt {
            runner::require_pi_chatgpt()?;
        }
        if self.route == Route::Gemini {
            ensure!(
                std::env::var("GEMINI_API_KEY").is_ok_and(|v| !v.trim().is_empty()),
                "请设置 GEMINI_API_KEY，重新打开 PiNode"
            )
        }
        if self.route == Route::Pi {
            ensure!(self.model.contains('/'), "请填写 provider/model");
        }
        let route = self.route;
        let tool = route
            .is_external()
            .then(|| self.tools.invocation(route))
            .transpose()?;
        let pi_tool = if matches!(route, Route::Pi | Route::PiChatGpt) {
            self.pi_tool
                .map(|tool| self.tools.invocation(tool))
                .transpose()?
        } else {
            None
        };
        if let Some(tool) = &pi_tool {
            runner::validate_pi_tool(tool)?;
        }
        let model = self.model.trim().to_owned();
        let label = match route {
            Route::PiChatGpt => format!("Pi · ChatGPT 订阅 · {}", runner::GPT_MODEL),
            Route::Pi => format!("Pi · {model}"),
            _ => route.name().into(),
        };
        let prompt = if route == Route::RustTests && self.prompt.trim().is_empty() {
            "运行 cargo test".to_owned()
        } else if let Some(tool) = &tool {
            tool.title()
        } else {
            self.prompt.clone()
        };
        let (id, base, input) = self.p()?.start(n, &prompt, &label)?;
        let dir = self.workdir(id)?;
        let root = self.p()?.root.clone();
        if !route.is_external() {
            self.prompt.clear();
        }
        if pi_tool.is_some() {
            self.pi_tool = None;
        }
        if route == Route::Manual {
            match project::create_worktree(&root, &dir, &base) {
                Ok(()) => {
                    self.p()?.await_manual_snapshot(id)?;
                }
                Err(e) => self.p()?.finish(id, Err(e))?,
            }
        } else {
            let (send, done) = mpsc::channel();
            let (live, events) = mpsc::channel();
            let (client, interactive) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let session = self.p()?.keep_session_alive();
            thread::spawn(move || {
                let _session = session;
                let result = (|| {
                    project::create_worktree(&root, &dir, &base)?;
                    let reply = match (tool, pi_tool) {
                        (Some(tool), _) => tool.run(&dir, stop, &live)?,
                        (_, Some(tool)) => runner::execute_pi_with_tool(
                            route, &dir, &input, &model, stop, &live, tool,
                        )?,
                        _ => runner::execute(route, &dir, &input, &model, stop, &live, &client)?,
                    };
                    let snapshot = project::snapshot(&dir)?;
                    Ok((reply, snapshot))
                })();
                let _ = send.send(result);
            });
            self.job = Some(Job {
                id,
                started: Instant::now(),
                interactive,
                permission: None,
                reply: String::new(),
                done,
                events,
                pending_events: Vec::new(),
                result: None,
                cancel,
            });
        }
        self.reload()?;
        self.show_node(id);
        Ok(())
    }
    fn poll(&mut self) -> Result<()> {
        let Some(j) = &mut self.job else {
            return Ok(());
        };
        // Once done is delivered, every event sent by this worker is already queued.
        if j.result.is_none() {
            j.result = match j.done.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("执行线程已停止")))
                }
            };
        }
        let mut asked = false;
        for event in j.interactive.try_iter() {
            match event {
                runner::acp::Event::Text(text) => j.reply.push_str(&text),
                runner::acp::Event::Permission(p) => {
                    j.permission = Some(p);
                    asked = true;
                }
            }
        }
        j.pending_events.extend(j.events.try_iter());
        let id = j.id;
        let project = self.project.as_ref().context("请先打开工程")?;
        if let Some(last) = j.pending_events.last() {
            let transaction = project.db.unchecked_transaction()?;
            {
                let mut statement = transaction.prepare("INSERT INTO events VALUES(?,?)")?;
                for event in &j.pending_events {
                    statement.execute(params![id, event])?;
                }
            }
            transaction.commit()?;
            self.status.clone_from(last);
            match &mut self.events {
                Some((cached, rows)) if *cached == id => rows.append(&mut j.pending_events),
                _ => j.pending_events.clear(),
            }
        }
        let finished = match &j.result {
            Some(result) => {
                project.finish_ref(id, result)?;
                true
            }
            None => false,
        };
        if asked {
            self.reveal_turn(id);
        }
        if !finished {
            return Ok(());
        }
        self.job = None;
        self.reload()?;
        self.status = format!("Turn #{id} · {}", self.node(Some(id)).unwrap().status);
        Ok(())
    }
    fn diff(&mut self, n: &Node) -> Result<()> {
        let base = self
            .node(self.compare)
            .map(|n| n.snapshot.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&n.base);
        let diff = git(
            &self.p()?.root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                base,
                &n.snapshot,
                "--",
            ],
        )?;
        self.detail = Some((
            "版本差异".into(),
            if diff.is_empty() {
                "两个版本的文件内容相同。".into()
            } else {
                diff
            },
        ));
        Ok(())
    }
    fn save_decision(&mut self, id: i64, scope: DecisionScope) -> Result<()> {
        self.p()?.save_decision(id, &self.decision, scope)?;
        self.decision = self.decision.trim().to_owned();
        self.reload()?;
        self.status = if self.decision.trim().is_empty() {
            "已清除记忆".into()
        } else {
            "已保存记忆".into()
        };
        Ok(())
    }
    fn report(&mut self, r: Result<()>) {
        if let Err(e) = r {
            self.status = format!("{e:#}");
            self.last_error = Some(self.status.clone());
        }
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        if self.job.is_none() && self.status.is_empty() {
            return;
        }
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
                    if let Some(j) = &self.job {
                        ui.add(egui::Spinner::new().size(10.).color(t.fg));
                        let seconds = j.started.elapsed().as_secs();
                        ui.label(small(format!(
                            "#{} 运行中 · {}:{:02}",
                            j.id,
                            seconds / 60,
                            seconds % 60
                        )));
                        ui.add_space(8.);
                        if ui
                            .add(egui::Button::new(small("停止".into())).frame(false))
                            .clicked()
                        {
                            j.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.add_space(8.);
                    }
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

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        #[cfg(windows)]
        {
            let now = Instant::now();
            if now >= self.next_runtime_refresh {
                self.next_runtime_refresh = now + PROJECT_REFRESH_INTERVAL;
                match pinode::runtime::refresh() {
                    Ok(true) => self.canvas.relayout(&self.nodes),
                    Ok(false) => {}
                    Err(error) => self.last_error = Some(format!("{error:#}")),
                }
            }
            ctx.request_repaint_after(self.next_runtime_refresh.saturating_duration_since(now));
        }
        let poll = self.poll();
        self.report(poll);
        let scan = self.poll_scan(ctx);
        self.report(scan);
        if self.releases.poll() {
            let result = self.reload();
            self.report(result);
        }
        let refresh = self.refresh_project(ctx);
        self.report(refresh);
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.releases.busy() {
                self.closing = true;
                self.releases.cancel();
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if let Some(j) = &self.job {
                self.closing = true;
                j.cancel.store(true, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        if self.closing && self.job.is_none() && !self.releases.busy() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.job.is_some() || self.releases.busy() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        #[cfg(windows)]
        chrome::resize_border(ctx);
        let workspace = self.project.is_some() && !self.opening;
        self.title_bar(ctx, workspace);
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
                            if button(ui, "查看详情", Kind::Secondary).clicked() {
                                self.detail = Some(("操作未完成".into(), message.clone()));
                            }
                            ui.add(egui::Label::new(first_line(&message)).truncate())
                                .on_hover_text(&message);
                        });
                    });
                });
        }
        let view_command = self.receive_view_command(ctx);
        if workspace && self.releases.open {
            self.release_workspace(ctx);
            return;
        }
        if !workspace {
            self.welcome(ctx);
            return;
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::N,
            ))
        }) {
            self.new_module(ctx);
        }
        {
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
                self.show_right = !self.show_right;
            }
            if !ctx.wants_keyboard_input()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.choose(None);
            }
            if ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND,
                    egui::Key::Num0,
                ))
            }) {
                if let Some(id) = self.selected {
                    self.canvas.focus(id);
                }
            }
        }
        self.status_bar(ctx);
        if self.show_left {
            self.sidebar(ctx);
        }
        if self.show_right {
            self.inspector(ctx);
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
                self.graph_workspace(ui);
            });
        self.complete_view_command(view_command);
        if let Some((heading, body)) = &self.detail {
            let mut open = true;
            egui::Window::new(heading)
                .open(&mut open)
                .default_size([560., 460.])
                .show(ctx, |ui| {
                    egui::ScrollArea::both().show(ui, |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(body).monospace())
                                .selectable(true),
                        );
                    });
                });
            if !open {
                self.detail = None;
            }
        }
    }
}
