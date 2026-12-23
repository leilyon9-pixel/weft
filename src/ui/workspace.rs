use super::background::{Action, Job};
use super::*;
use anyhow::{Context, ensure};
use weft::flow::{
    self, Flow, RoleEntry, Run, RunStatus, Step, Workflow, WorkflowEntry, WorkflowView,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Workspace {
    pub definitions: Vec<WorkflowEntry>,
    pub roles: Vec<RoleEntry>,
    pub runs: Vec<Run>,
    pub dir: Option<PathBuf>,
    pub view: Option<WorkflowView>,
    pub run_id: Option<i64>,
    /// The version of the run's plan that `view` shows.
    pub plan: i64,
    /// The reviews of the run's plan and the versions that came of them.
    pub revisions: Vec<flow::Revision>,
    /// An earlier version of the plan, on the canvas to be read.
    pub shown: Option<i64>,
    /// The detail area tells how the plan changed.
    pub change_open: bool,
    pub steps: Vec<Step>,
    pub inspect: timeline::Inspection,
    /// What is being typed for a waiting step, by step.
    pub notes: std::collections::HashMap<i64, String>,
    /// The editing of each definition opened, by directory.
    pub sessions: std::collections::HashMap<PathBuf, edit::Session>,
    pub typing: Option<edit::Typing>,
    /// Shared roles a node can be added from as they are, as `<id>@<version>`
    /// and title.
    pub addable: Vec<(String, String)>,
    pub todo_collapsed: bool,
    /// The message whose proposed workflow is on the canvas, unsaved.
    pub preview: Option<i64>,
    pub version: Option<u64>,
    pub poll_at: Option<Instant>,
    /// When the trigger server was last looked for.
    served_at: Option<Instant>,
    last_tick: Option<Instant>,
    pub starting: Option<i64>,
    pub follow: bool,
    /// Why the node positions on show are not the ones on disk.
    pub layout_error: Option<String>,
}

impl Workspace {
    pub fn active(&self) -> Option<&Run> {
        self.runs.iter().find(|r| Some(r.id) == self.run_id)
    }
    pub fn latest(&self) -> Option<&Step> {
        self.steps.iter().rev().find(|s| !s.superseded)
    }
    pub fn busy(&self) -> bool {
        self.runs.iter().any(|r| r.status == RunStatus::Running)
    }
    pub fn title(&self) -> String {
        let name = self
            .view
            .as_ref()
            .map(|v| v.workflow.name.as_str())
            .unwrap_or("选择工作流");
        match self.run_id {
            Some(id) => format!("{name}  /  #{id}"),
            None => name.to_owned(),
        }
    }
    pub(super) fn reload_runs(&mut self, db: &Flow, project: &Path) -> Result<()> {
        self.runs = db
            .runs()?
            .into_iter()
            .filter(|r| Path::new(&r.product) == project)
            .collect();
        Ok(())
    }
}

impl App {
    pub(super) fn rescan(&mut self) -> Result<()> {
        let project = self.project.as_deref().context("请先打开工程")?;
        self.work.definitions = flow::discover(project)?;
        self.work.roles = flow::discover_roles(project)?;
        if self.work.run_id.is_none()
            && let Some(dir) = self.work.dir.clone()
        {
            self.load_workflow(dir, None)?;
        } else if self.work.view.is_none()
            && let Some(entry) = self.work.definitions.iter().find(|w| w.error.is_none())
        {
            self.load_workflow(entry.path.clone(), None)?;
        }
        Ok(())
    }

    pub(super) fn load_workflow(&mut self, dir: PathBuf, run: Option<i64>) -> Result<()> {
        self.settle_typing();
        let workflow = match run {
            Some(id) => self.db.as_ref().context("运行库不可用")?.workflow(id)?,
            None => Workflow::load(&dir)?,
        };
        let steps = match run {
            Some(id) => self.db.as_ref().unwrap().steps(id)?,
            None => Vec::new(),
        };
        if let Some(id) = run {
            let db = self.db.as_ref().unwrap();
            self.work.plan = db.plan_version(id)?;
            self.work.revisions = db.revisions(id)?;
        }
        let same = self.work.dir.as_ref() == Some(&dir);
        // A run shares the positions, and their history, with the workflow it
        // came from, which may be gone.
        let source = match run {
            Some(_) => Workflow::load(&dir).ok(),
            None => Some(workflow.clone()),
        };
        if let Some(source) = source {
            self.work
                .sessions
                .entry(dir.clone())
                .or_insert_with(|| edit::Session::new(dir.clone(), source.clone()))
                .sync(source);
        }
        let session = self.work.sessions.get(&dir);
        let (positions, layout_error) = session.map_or_else(Default::default, |s| s.positions());
        let mut view = match (run, session) {
            (None, Some(session)) => session.doc.view(),
            _ => workflow.view(),
        };
        // What the drawing of a run reads.
        self.work.steps = steps;
        self.work.shown = None;
        self.work.change_open = false;
        let mut canvas = if let Some(id) = run {
            let (drawn, canvas) = self.draw_run(id, &positions)?;
            view = drawn;
            canvas
        } else {
            view.layout = positions;
            Canvas::from_view(&view)
        };
        if same && run == self.work.run_id {
            canvas.keep_view(&self.canvas);
        }
        if !same || self.composer.is_none() {
            self.composer = Some(composer::Composer::new(&workflow.name));
        }
        self.canvas = canvas;
        self.work.dir = Some(dir);
        self.work.preview = None;
        self.work.view = Some(view);
        self.work.run_id = run;
        self.work.inspect = Default::default();
        self.work.starting = None;
        self.work.follow = false;
        self.work.layout_error = layout_error;
        self.last_error = None;
        self.update_status();
        self.refresh_subject();
        self.find_addable();
        self.sync_inspector()?;
        Ok(())
    }

    /// The shared roles that make a complete node with nothing to fill in.
    fn find_addable(&mut self) {
        let addable = match (&self.work.dir, &self.project, self.session()) {
            (Some(dir), Some(project), Some(session)) => self
                .work
                .roles
                .iter()
                .map(|r| (format!("{}@{}", r.id, r.version), r.title.clone()))
                .filter(|(spec, _)| {
                    let mut tried = session.doc.clone();
                    tried.add_shared_node(dir, project, spec).is_ok() && tried.issues(dir).is_empty()
                })
                .collect(),
            _ => Vec::new(),
        };
        self.work.addable = addable;
    }

    pub(super) fn show_run(&mut self, id: i64) -> Result<()> {
        let run = self
            .work
            .runs
            .iter()
            .find(|r| r.id == id)
            .context("找不到这次运行")?;
        self.load_workflow(PathBuf::from(&run.workflow), Some(id))?;
        self.work.follow = true;
        self.follow_latest();
        self.sync_inspector()
    }

    pub(super) fn choose_node(&mut self, id: &str, focus: bool) -> Result<()> {
        self.work.follow = false;
        self.canvas.selected_edge = None;
        if focus {
            self.canvas.focus_id(id)?;
        } else {
            self.canvas.select_id(id)?;
        }
        self.sync_inspector()
    }

    /// Redraws the canvas from the session of the definition on show.
    pub(super) fn show_session(&mut self) -> Result<()> {
        let Some(dir) = self.work.dir.clone() else {
            return Ok(());
        };
        let Some(session) = self.work.sessions.get(&dir) else {
            return Ok(());
        };
        let (positions, layout_error) = session.positions();
        // A run goes on showing its own versions: only positions are read again.
        let (view, mut canvas) = match self.work.run_id {
            Some(id) => self.draw_run(id, &positions)?,
            None => {
                let mut view = session.doc.view();
                view.layout = positions;
                let canvas = Canvas::from_view(&view);
                (view, canvas)
            }
        };
        canvas.keep_view(&self.canvas);
        canvas.selected_edge = self.canvas.selected_edge.clone().filter(|edge| {
            view.edges
                .iter()
                .any(|e| e.from == edge.from && e.to == edge.to && e.back == edge.back)
        });
        if layout_error.is_some() {
            self.work.layout_error = layout_error;
        }
        self.canvas = canvas;
        self.work.view = Some(view);
        self.find_addable();
        self.sync_inspector()
    }

    /// Leaves the canvas with no workflow on it.
    pub(super) fn clear_canvas(&mut self) {
        self.work.run_id = None;
        self.work.shown = None;
        self.work.change_open = false;
        self.work.dir = None;
        self.work.view = None;
        self.work.preview = None;
        self.work.steps.clear();
        self.work.inspect = Default::default();
        self.work.starting = None;
        self.work.follow = false;
        self.work.layout_error = None;
        self.canvas = Canvas::default();
        self.composer = None;
        self.update_status();
    }

    fn follow_latest(&mut self) {
        if self.work.follow
            && let Some(step) = self.work.latest()
            && self.canvas.selected_id() != Some(&step.node)
        {
            let _ = self.canvas.select_id(&step.node);
        }
    }

    pub(super) fn update_status(&mut self) {
        self.status = if self.work.starting.is_some() {
            "正在检查工作流和订阅连接…".into()
        } else if let Some(run) = self.work.active()
            && self.layout.open
        {
            format!("#{}  {}", run.id, run.name)
        } else if let Some(run) = self.work.active() {
            let step = self.work.latest();
            let activity = step.map_or("", |s| {
                if s.activity.is_empty() {
                    &s.reason
                } else {
                    &s.activity
                }
            });
            let node = step.and_then(|s| {
                let view = self.work.view.as_ref()?;
                view.workflow.node(&s.node).ok()
            });
            format!(
                "#{}  {}  ·  {}  ·  {}  {}",
                run.id,
                run.name,
                run_state(run),
                node.map_or("", |n| n.title.as_str()),
                activity
            )
        } else if let Some(view) = &self.work.view
            && self.work.dir.is_none()
        {
            format!(
                "预览 · {} · {} 个节点 · 尚未保存",
                view.workflow.name,
                view.workflow.nodes.len()
            )
        } else if let Some(view) = &self.work.view {
            format!(
                "{}  ·  {} 个节点  ·  工作流定义",
                view.workflow.name,
                view.workflow.nodes.len()
            )
        } else {
            "对话建图 · 确认后保存到工程".into()
        };
        // In front, where a narrow window does not cut it off.
        if let Some(error) = &self.work.layout_error {
            self.status = format!("{error}  ·  {}", self.status);
        }
    }

    /// Whether a run can be acted on: nothing is executing it, here or
    /// elsewhere. Other runs do not matter.
    pub(super) fn run_idle(&self, id: i64) -> bool {
        self.jobs.iter().all(|(run, _)| *run != Some(id))
            && !self
                .work
                .runs
                .iter()
                .any(|r| r.id == id && r.status == RunStatus::Running)
    }

    pub(super) fn launch(&mut self, action: Action) -> Result<()> {
        let project = self.project.as_deref().context("请先打开工程")?;
        ensure!(self.db.is_some(), "运行库不可用");
        if matches!(action, Action::Stop(_)) {
            ensure!(self.stop_job.is_none(), "正在请求停止");
            self.stop_job = Some(Job::launch(project, action)?);
            return Ok(());
        }
        let run = action.run();
        match run {
            Some(id) => ensure!(self.run_idle(id), "运行 #{id} 正在执行"),
            None => ensure!(self.work.starting.is_none(), "上一个运行还在开始"),
        }
        // What is about to run is the plan in effect.
        if self.work.shown.is_some() {
            self.show_version(None)?;
        }
        let start = matches!(action, Action::Start(..));
        // A run reads the definition from disk, typed text included.
        self.settle_typing();
        let project = self.project.as_deref().context("请先打开工程")?;
        self.jobs.push((run, Job::launch(project, action)?));
        if start {
            self.work.starting = Some(self.work.runs.first().map_or(0, |r| r.id));
        } else {
            self.work.inspect.pinned = None;
            self.work.follow = true;
        }
        self.last_error = None;
        self.layout.show();
        self.update_status();
        Ok(())
    }

    /// Starts the server behind the triggers if there are any and it is gone.
    fn keep_triggers_served(&mut self) -> Result<()> {
        const EVERY: Duration = Duration::from_secs(10);
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        if self.work.served_at.is_some_and(|at| at.elapsed() < EVERY) {
            return Ok(());
        }
        self.work.served_at = Some(Instant::now());
        db.start_server_if_needed()
    }

    pub(super) fn poll_workspace(&mut self, ctx: &egui::Context) -> Result<()> {
        self.keep_triggers_served()?;
        let Some(project) = self.project.as_deref() else {
            return Ok(());
        };
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let now = Instant::now();
        let interval = weft::view_control::POLL_INTERVAL;
        ctx.request_repaint_after(interval);
        if self.work.poll_at.is_some_and(|at| now < at) {
            return Ok(());
        }
        self.work.poll_at = Some(now + interval);
        let mut finished = false;
        // `None` while the job goes on, else whether it went wrong.
        let mut ended = |job: &mut Job| match job.finished() {
            Ok(false) => None,
            result => {
                finished = true;
                let failed = result.is_err();
                if let Err(e) = result {
                    self.last_error = Some(format!("{e:#}"));
                }
                Some(failed)
            }
        };
        self.stop_job.take_if(|job| ended(job).is_some());
        let pending = self.jobs.iter().rposition(|(run, _)| run.is_none());
        let (mut start_ended, mut index) = (false, 0);
        self.jobs.retain_mut(|(_, job)| {
            let result = ended(job);
            if Some(index) == pending {
                start_ended = result.is_some();
                if result == Some(true) {
                    self.work.starting = None;
                }
            }
            index += 1;
            result.is_none()
        });
        let version = db.data_version()?;
        let tick = self.work.busy()
            && self
                .work
                .last_tick
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if self.work.version == Some(version) && !finished && !tick {
            return Ok(());
        }
        if tick {
            db.recover_abandoned()?;
            self.work.last_tick = Some(now);
        }
        self.work.reload_runs(db, project)?;
        // The run that was asked for here, not one a trigger started meanwhile.
        let started = self.work.starting.and_then(|previous| {
            let dir = self.work.dir.as_deref();
            self.work
                .runs
                .iter()
                .find(|r| {
                    r.id > previous && r.origin.is_none() && dir == Some(Path::new(&r.workflow))
                })
                .map(|r| r.id)
        });
        if start_ended && started.is_none() {
            self.work.starting = None;
        }
        if let Some(id) = started {
            if let Some(c) = &mut self.composer {
                c.clear();
            }
            self.show_run(id)?;
        } else if let Some(id) = self.work.run_id {
            // The run on show goes on being followed while another one starts.
            let steps = db.steps(id)?;
            let plan = db.plan_version(id)?;
            let mut redraw = steps.len() != self.work.steps.len() || plan != self.work.plan;
            self.work.plan = plan;
            self.work.revisions = db.revisions(id)?;
            self.work.steps = steps;
            // A rerun may have made the version on show the current one.
            if self.work.shown == Some(plan) {
                self.work.shown = None;
                redraw = true;
            }
            // An earlier version stays as it is read.
            if self.work.shown.is_none() {
                if redraw {
                    // Positions on screen stay, saved or not.
                    let saved = self.work.view.as_ref().map(|v| v.layout.clone());
                    let (view, mut canvas) = self.draw_run(id, &saved.unwrap_or_default())?;
                    canvas.keep_view(&self.canvas);
                    self.work.view = Some(view);
                    self.canvas = canvas;
                } else if let Some(view) = &self.work.view {
                    self.canvas.update_steps(view, &self.work.steps);
                }
                self.follow_latest();
            }
            self.sync_inspector()?;
        }
        self.work.version = Some(version);
        self.update_status();
        Ok(())
    }

    pub(super) fn sync_inspector(&mut self) -> Result<()> {
        self.work.inspect.sync(
            self.db.as_ref(),
            self.work.run_id,
            self.canvas.selected_id(),
            self.work.view.as_ref(),
            // How the run went says nothing about an earlier version.
            if self.work.shown.is_some() {
                &[]
            } else {
                &self.work.steps
            },
        )
    }
}
