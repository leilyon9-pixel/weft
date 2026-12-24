//! Runs a workflow against a product repository, one node at a time. What each
//! node read and produced is recorded, so the next node to run follows from
//! the records alone.

use crate::{
    files,
    runner::{Limit, bind_children, run_logged, subscription_env},
    runtime::executor::{SESSION, Session as Kept, session_gone},
    sys::{command, create_worktree, data_dir, git},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod agent;
pub mod background;
mod chat;
pub use chat::{Applied, Apply, DEFAULT_MODEL, NodeSubject, chat_choice, chat_tier};
mod code;
mod commit;
mod conversation;
pub use conversation::{Conversation, Message, SavedMessage, Scope, Speaker};
mod definition;
mod each;
pub mod layout;
mod picture;
pub use picture::{Picture, picture_at};
mod process;
pub(crate) use process::label as call_label;
pub use process::{Activity, is_structured, summary, tool_event};
mod progress;
pub(crate) use progress::{TASKS, tasks_event};
pub use progress::{
    FileScan, Progress, StepFile, Task, TaskStatus, by_directory, listed_tasks, progress_line,
    step_path,
};
mod prompt;
mod proposal;
pub use proposal::preview;
mod replan;
mod revise;
pub use revise::Revised;
mod role;
mod score;
mod store;
mod trial;
mod trigger;
pub use trigger::AutoStart;
mod webhook;
#[cfg(test)]
mod tests;

use code::{Code, Mixed, State, fingerprint};
use definition::{fill, split_ref};
use store::{Finish, NewStep, Store};

pub use definition::{
    Agent, CHANGES, COMMENT, CONSTRAINTS, Each, Edge, End, Give, ITEM, Issue, Kind, LOG, Link, Node,
    NodeEdit, Better, KeepBest, OnFail, Part, REQUIREMENT, Removal, Workflow, WorkflowEntry, WorkflowView,
    discover,
};
pub use prompt::{PromptLayers, short_fingerprint, source_label, tail};
pub use replan::changed_nodes;
pub use role::{
    Role, RoleEntry, RoleUsage, Slot, discover_roles, extract_from_node, find_roles_dir,
};
pub use store::{
    Author, Conclusion, Ending, Input, Item, Origin, Outcome, Output, Revision, Run, RunStatus, Step,
    StepEvent, StepStatus, Trigger, Wait,
};
pub use trial::{Case, TrialOptions, TrialReport, run_trial};

const DEFAULT_TIMEOUT_MINUTES: u64 = 60;
/// A command exits with this to say it could not test at all (sysexits
/// `EX_TEMPFAIL`): the step is cut short rather than failed.
const UNTESTED_EXIT: i32 = 75;

pub struct Flow {
    home: PathBuf,
    store: Store,
}

/// A run being executed.
struct Session {
    run: Run,
    workflow: Workflow,
    dir: PathBuf,
    product: PathBuf,
    cache: PathBuf,
    cancel: Arc<AtomicBool>,
}

enum StartAt {
    Next,
    Resume,
    Rerun(Step),
}

enum Next<'a> {
    Run(PlannedStep<'a>),
    /// The failed step to look at the plan for before going back.
    Review(i64),
    Wait(Wait),
    Done,
}

/// One execution of a node, and why it happens.
struct PlannedStep<'a> {
    node: &'a Node,
    trigger: Trigger,
    cause: Option<i64>,
    /// The step this one takes over from because it was cut short.
    redo: Option<Step>,
}

/// How a step ended when nothing cut it short.
struct Verdict {
    passed: bool,
    reason: String,
    /// The step finishes the run here.
    ending: Option<Ending>,
}
impl Verdict {
    fn passed() -> Self {
        Self {
            passed: true,
            reason: String::new(),
            ending: None,
        }
    }
    fn failed(reason: String) -> Self {
        Self {
            passed: false,
            reason,
            ending: None,
        }
    }

    /// What an agent node's outputs come to. Ending the run is looked at
    /// before passing.
    fn of<'a>(node: &Node, output: impl Fn(&str) -> &'a str) -> Self {
        if let Some(end) = &node.end {
            let value = output(&end.when);
            if end.is.iter().any(|v| v == value) {
                return Self {
                    ending: Some(Ending {
                        conclusion: value.into(),
                        reason: output(&end.reason).into(),
                    }),
                    ..Self::passed()
                };
            }
        }
        match node.pass.iter().find(|(name, want)| output(name) != want.as_str()) {
            Some((name, _)) => Self::failed(format!("{name} 是 {}", output(name))),
            None => Self::passed(),
        }
    }
}

impl Flow {
    pub fn open() -> Result<Self> {
        Self::open_in(data_dir()?)
    }

    pub fn open_in(home: PathBuf) -> Result<Self> {
        Ok(Self {
            store: Store::open(&home)?,
            home,
        })
    }

    pub fn runs(&self) -> Result<Vec<Run>> {
        self.store.runs()
    }

    pub fn run(&self, id: i64) -> Result<Run> {
        self.store.run(id)
    }

    pub fn steps(&self, run: i64) -> Result<Vec<Step>> {
        self.store.steps(run)
    }

    fn active_steps(&self, run: i64) -> Result<Vec<Step>> {
        Ok(self
            .steps(run)?
            .into_iter()
            .filter(|s| !s.superseded)
            .collect())
    }

    /// Long-lived observers also notice a CLI that ended without finishing a step.
    pub fn recover_abandoned(&self) -> Result<()> {
        self.store.recover()
    }

    pub fn data_version(&self) -> Result<u64> {
        self.store.data_version()
    }

    pub fn events(&self, step: i64, after_seq: i64) -> Result<Vec<StepEvent>> {
        self.store.events(step, after_seq)
    }

    /// Previews the isolated prompt layers sent to a node without calling any model.
    pub fn preview(
        &self,
        workflow_dir: &Path,
        node_id: &str,
        run_id: Option<i64>,
        product: Option<&Path>,
    ) -> Result<PromptLayers> {
        if let Some(id) = run_id {
            let workflow = self.workflow(id)?;
            let node = workflow.node(node_id)?;
            let steps = self.steps(id)?;
            let product_dir = self.product(id);
            if let Some(step) = steps.iter().rev().find(|s| !s.superseded && s.node == node_id) {
                let inputs = self.inputs(step.id)?;
                let mut notices = Vec::new();
                if let Some(cause) = step.cause
                    && let Some(failed_step) = steps.iter().find(|s| s.id == cause)
                    && workflow.node(&failed_step.node).is_ok()
                {
                    notices.push(self.sent_back(&workflow, &steps, failed_step)?);
                }
                return prompt::layers(
                    &workflow,
                    node,
                    &product_dir,
                    &inputs,
                    &steps,
                    &notices,
                    step.item.as_ref(),
                );
            }
            return prompt::preview_definition(&workflow, node, Some(&product_dir));
        }
        let workflow = Workflow::load(workflow_dir)?;
        let node = workflow.node(node_id)?;
        prompt::preview_definition(&workflow, node, product)
    }

    pub fn inputs(&self, step: i64) -> Result<Vec<Input>> {
        self.store.inputs(step)
    }

    pub fn outputs(&self, step: i64) -> Result<Vec<Output>> {
        self.store.outputs(step)
    }

    /// The definition as this run uses it.
    pub fn workflow(&self, run: i64) -> Result<Workflow> {
        self.definition(run, self.plan_version(run)?)
    }

    /// The version of the plan the run goes by now. It begins at 1.
    pub fn plan_version(&self, run: i64) -> Result<i64> {
        self.store.plan_version(run)
    }

    /// The definition of any version the run has had, withdrawn ones included.
    pub fn definition(&self, run: i64, version: i64) -> Result<Workflow> {
        if version == 1 {
            return Workflow::load(&self.run_dir(run).join("workflow"));
        }
        self.store
            .plan(run, version)?
            .with_context(|| format!("运行 #{run} 没有计划 v{version}"))?
            .into_workflow()
    }

    /// Reviews of the run's plan and the versions it has had, oldest first.
    pub fn revisions(&self, run: i64) -> Result<Vec<Revision>> {
        let mut revisions = self.store.revisions(run)?;
        let steps = self.steps(run)?;
        for revision in &mut revisions {
            revision.outcome = replan::outcome(revision, &steps);
        }
        Ok(revisions)
    }

    /// What the run has used, on its steps and on reviewing its plan.
    pub fn total(&self, run: i64) -> Result<Total> {
        let mut sum = total(&self.steps(run)?);
        for review in self.revisions(run)? {
            sum.add(&Total::of(&review.usage));
        }
        Ok(sum)
    }

    /// The product copy this run works in.
    pub fn product(&self, run: i64) -> PathBuf {
        self.run_dir(run).join("product")
    }

    pub fn step_dir(&self, run: i64, step: i64) -> PathBuf {
        self.run_dir(run).join("steps").join(step.to_string())
    }

    fn run_dir(&self, run: i64) -> PathBuf {
        self.home.join("runs").join(run.to_string())
    }

    /// Creates a run and executes it until it finishes or needs the user.
    pub fn start(
        &self,
        workflow: &Path,
        product: &Path,
        requirement: &Path,
        report: &dyn Fn(&str),
    ) -> Result<i64> {
        let text = fs::read_to_string(requirement)
            .with_context(|| format!("无法读取需求 {}", requirement.display()))?;
        self.start_text(workflow, product, &text, report)
    }

    pub fn start_text(
        &self,
        workflow: &Path,
        product: &Path,
        text: &str,
        report: &dyn Fn(&str),
    ) -> Result<i64> {
        self.start_from(workflow, product, text, None, report)?
            .context("运行没有开始")
    }

    /// The one way a run begins. With an `origin` it comes off the trigger
    /// queue: if the entry is gone, nothing happens.
    fn start_from(
        &self,
        workflow: &Path,
        product: &Path,
        text: &str,
        origin: Option<&Origin>,
        report: &dyn Fn(&str),
    ) -> Result<Option<i64>> {
        let source = std::path::absolute(workflow)?;
        let definition = check(&source, Some(product))?;
        let product = crate::sys::git_root(product)?;
        let base = git(&product, &["rev-parse", "HEAD"])?;
        let summary = requirement_summary(text)?;

        // Until the run is recorded its number is only spoken for by this.
        let library = self.store.lock_library()?;
        if let Some(origin) = origin
            && !self.auto_start(origin.trigger)?.queued
        {
            return Ok(None);
        }
        let id = self.store.next_run_id()?;
        // Taken before anyone can see the run, and kept until it ends.
        let _lock = self.store.lock_run(id)?;
        let branch = format!("weft/run-{id}");
        git(&product, &["branch", &branch, &base])?;
        let dir = self.run_dir(id);
        definition.save(&dir.join("workflow"))?;
        fs::write(revise::requirement_file(&dir), text)?;
        create_worktree(&product, &self.product(id), &base)?;
        git(&self.product(id), &["switch", "--quiet", &branch])?;
        // Taking the entry off the queue and recording the run go together.
        let recorded = self.store.db.unchecked_transaction()?;
        self.store.add_run(
            id,
            &definition.name,
            &source,
            &product,
            summary,
            &base,
            &branch,
        )?;
        if let Some(origin) = origin {
            self.store.set_origin(id, origin)?;
        }
        recorded.commit()?;
        drop(library);
        report(&format!("运行 #{id} · {}", definition.name));
        if !git(&product, &["status", "--porcelain"])?.is_empty() {
            report("产品仓库有未提交的改动，这次运行看不到它们");
        }
        self.advance(id, StartAt::Next, report)?;
        Ok(Some(id))
    }

    pub fn decide_step(
        &self,
        id: i64,
        expected: Option<i64>,
        pass: bool,
        note: &str,
        constraints: &str,
        report: &dyn Fn(&str),
    ) -> Result<()> {
        let _lock = self.store.lock_run(id)?;
        let run = self.run(id)?;
        if run.status != RunStatus::Waiting || run.wait != Some(Wait::Confirm) {
            bail!("运行 #{id} 现在没有要确认的事");
        }
        self.mend(&run)?;
        if !pass && note.trim().is_empty() {
            bail!("打回时用 --note 写明要改什么");
        }
        if !pass && !constraints.trim().is_empty() {
            bail!("打回时不能设置生效约束，请将修改要求写入 --note");
        }
        let steps = self.active_steps(id)?;
        let step = steps.last().context("运行没有记录")?;
        ensure!(
            expected.is_none_or(|expected| expected == step.id)
                && step.status == StepStatus::Waiting,
            "待审批的步骤已变化，请刷新后确认"
        );
        self.take_back_commit(&run)?;
        let outputs_dir = self.step_dir(id, step.id).join("outputs");
        let comment_file = outputs_dir.join(format!("{COMMENT}.md"));
        fs::write(&comment_file, note)?;
        self.output(step.id, COMMENT, &comment_file)?;
        if pass {
            let constraints_file = outputs_dir.join(format!("{CONSTRAINTS}.md"));
            fs::write(&constraints_file, constraints)?;
            self.output(step.id, CONSTRAINTS, &constraints_file)?;
        }
        self.store.finish_step(
            step.id,
            &Finish {
                status: if pass {
                    StepStatus::Passed
                } else {
                    StepStatus::Failed
                },
                reason: if pass { "" } else { "被打回" },
                ending: None,
                after: &step.before,
                denied: json!([]),
                usage: json!({}),
            },
        )?;
        self.store.continue_run(id, false)?;
        self.advance(id, StartAt::Next, report)
    }

    /// Continues a run that was cut short, stopped or ran out of attempts.
    pub fn resume(
        &self,
        id: i64,
        more: Option<u64>,
        allow_extra_usage: bool,
        report: &dyn Fn(&str),
    ) -> Result<()> {
        let _lock = self.store.lock_run(id)?;
        let run = self.run(id)?;
        match (run.status, run.wait) {
            (RunStatus::Waiting, Some(Wait::Confirm)) => {
                bail!("运行 #{id} 在等你确认，用 flow decide 处理")
            }
            (RunStatus::Waiting | RunStatus::Stopped, _) => {}
            (status, _) => bail!("运行 #{id} {}，不能继续", status.as_str()),
        }
        self.mend(&run)?;
        let workflow = self.workflow(id)?;
        let steps = self.active_steps(id)?;
        let failed = steps.last().filter(|s| s.status == StepStatus::Failed);
        let mut exhausted = None;
        if let Some(step) = failed {
            let node = workflow.node(&step.node)?;
            exhausted = loops(node, &steps)
                .filter(|(used, allowed)| used >= allowed)
                .map(|_| step.id);
        }
        match (exhausted, more) {
            (Some(step), Some(more)) if more > 0 => self.store.allow_more(step, more)?,
            (Some(_), _) => bail!("回边次数已用完，用 --more N 追加"),
            (None, Some(_)) => bail!("回边次数还没有用完，不需要 --more"),
            (None, None) => {}
        }
        self.take_back_commit(&run)?;
        self.store.continue_run(id, allow_extra_usage)?;
        self.advance(id, StartAt::Resume, report)
    }

    /// Stops a run. One that is executing stops shortly after this returns.
    pub fn stop(&self, id: i64) -> Result<()> {
        match self.run(id)?.status {
            RunStatus::Running => self.store.request_stop(id),
            RunStatus::Waiting => self.store.set_run(id, RunStatus::Stopped, None),
            status => bail!("运行 #{id} {}，不用停止", status.as_str()),
        }
    }

    /// Replay the latest active occurrence in the frozen workflow. Later
    /// steps share the same worktree, including any later independent writers.
    pub fn rerun(&self, id: i64, node: &str, report: &dyn Fn(&str)) -> Result<()> {
        let _lock = self.store.lock_run(id)?;
        self.replay(id, node, None, report)
    }

    fn replay(
        &self,
        id: i64,
        node: &str,
        change: Option<(i64, &Workflow, &Value)>,
        report: &dyn Fn(&str),
    ) -> Result<()> {
        let run = self.run(id)?;
        ensure!(run.status != RunStatus::Running, "运行 #{id} 正在执行");
        self.mend(&run)?;
        let workflow = self.workflow(id)?;
        workflow.node(node)?;
        let mut steps = self.steps(id)?;
        let index = steps
            .iter()
            .rposition(|s| !s.superseded && s.node == node)
            .with_context(|| format!("节点 {node} 还没有可重跑的记录"))?;
        let target = &steps[index];
        // Inside a loop only the item at hand is redone: going back to an
        // earlier one would throw away what came after it.
        let active: Vec<Step> = self.active_steps(id)?;
        if let Some(at) = self.current_item(&workflow, node, &active)?
            && target.item.as_ref() != Some(&at)
        {
            let ran: Vec<_> = workflow
                .order()
                .into_iter()
                .filter(|n| {
                    active
                        .iter()
                        .any(|s| s.node == n.id && s.item.as_ref() == Some(&at))
                })
                .map(|n| n.id.as_str())
                .collect();
            let ran = match ran.is_empty() {
                true => "这一项还没有步骤执行过，用 flow resume 继续".into(),
                false => format!("这一项可以重跑：{}", ran.join("、")),
            };
            bail!(
                "当前是{}「{}」，{node} 在这一项还没有执行过；{ran}",
                at.place(),
                at.text
            );
        }
        if let Some((_, new, _)) = change {
            // A new dependency must already be available at the checkpoint.
            for name in &new.node(node)?.reads {
                if name == REQUIREMENT || name == ITEM {
                    continue;
                }
                let (source, key) = split_ref(name).context("输入引用有误")?;
                let item = target.item.as_ref().filter(|item| {
                    new.each_of(source)
                        .is_some_and(|(end, _)| end.id == item.each)
                });
                let prior = steps[..index]
                    .iter()
                    .rev()
                    .find(|s| {
                        !s.superseded
                            && s.node == source
                            && s.status == StepStatus::Passed
                            && item.is_none_or(|item| s.item.as_ref() == Some(item))
                    })
                    .with_context(|| {
                        format!("检查点之前没有 {source} 的有效产出，请保存工作流后新建运行")
                    })?;
                let output = self
                    .outputs(prior.id)?
                    .into_iter()
                    .find(|o| o.name == key)
                    .context("缺少上游产出")?;
                ensure!(
                    fingerprint(&fs::read(output.path)?)? == output.fingerprint,
                    "上游产出 {name} 已改变"
                );
            }
        }
        let (last_index, last) = steps
            .iter()
            .enumerate()
            .rfind(|(_, s)| !s.superseded)
            .context("没有运行记录")?;
        let current = if last.status == StepStatus::Waiting {
            &last.before
        } else {
            &last.after
        };
        ensure!(
            !current.is_empty(),
            "缺少运行结束时的快照，请先恢复中断的运行"
        );
        for step in steps[index..].iter().filter(|s| !s.superseded) {
            for input in self.inputs(step.id)? {
                if input.from_step.is_none_or(|source| source < target.id) {
                    ensure!(
                        fingerprint(
                            &fs::read(&input.path)
                                .with_context(|| format!("缺少输入 {}", input.name))?
                        )? == input.fingerprint,
                        "上游输入 {} 已改变，无法复用",
                        input.name
                    );
                }
            }
        }
        let product = self.product(id);
        let index_file = self.run_dir(id).join("index");
        let code = Code {
            dir: &product,
            index: &index_file,
            base: &run.base,
        };
        code.on_branch(&run.branch)?;
        let checkpoint = format!("refs/weft/run-{id}/{}-before", index + 1);
        ensure!(
            git(&product, &["rev-parse", "--verify", &checkpoint])? == target.before,
            "节点开始快照不匹配"
        );
        let end = if last.after.is_empty() || workflow.node(&last.node)?.kind == Kind::Human {
            "before"
        } else {
            "after"
        };
        let latest = format!("refs/weft/run-{id}/{}-{end}", last_index + 1);
        let head = git(&product, &["rev-parse", "HEAD"])?;
        let staged = git(&product, &["write-tree"])?;
        // A commit made by hand is not a change to the run; restoring drops it.
        ensure!(
            git_state(&product, &latest)?
                == self.before_commit(&run, head.clone(), staged.clone())?,
            "运行副本提交或暂存区已改变，无法安全重跑"
        );
        let (old_head, old_index) = git_state(&product, &checkpoint)?;
        ensure!(
            code.snapshot(&format!("run-{id}/pre-rerun"))? == *current,
            "运行副本有额外改动，无法安全重跑"
        );
        let found = State {
            tree: current.clone(),
            head,
            index: staged,
        };
        let back = State {
            tree: target.before.clone(),
            head: old_head,
            index: old_index,
        };
        let noted = steps[last_index].id;
        self.restore_noting(noted, &code, &run.branch, &back, &found, &found)?;
        if let Err(error) = self.store.restart(id, target.id, change) {
            self.restore_noting(noted, &code, &run.branch, &found, &back, &found)?;
            return Err(error);
        }
        self.advance(id, StartAt::Rerun(steps.remove(index)), report)
    }

    /// Restores, and if that leaves the copy neither one thing nor the other,
    /// notes on `step` what it `should` hold.
    fn restore_noting(
        &self,
        step: i64,
        code: &Code,
        branch: &str,
        to: &State,
        fallback: &State,
        should: &State,
    ) -> Result<()> {
        let restored = code.restore_state(branch, to, fallback);
        if restored.as_ref().is_err_and(|e| e.is::<Mixed>()) {
            self.store.event(step, "mixed", json!(should))?;
        }
        restored
    }

    /// Puts right a copy that a failed restore left mixed. Nothing may run on
    /// it, and nothing be compared with it, until this succeeds.
    fn mend(&self, run: &Run) -> Result<()> {
        let Some(last) = self.active_steps(run.id)?.pop() else {
            return Ok(());
        };
        let events = self.events(last.id, 0)?;
        let Some(mixed) = events
            .iter()
            .rfind(|e| matches!(e.kind.as_str(), "mixed" | "mended"))
            .filter(|e| e.kind == "mixed")
        else {
            return Ok(());
        };
        let should: State = serde_json::from_value(mixed.payload.clone())?;
        let product = self.product(run.id);
        let index_file = self.run_dir(run.id).join("index");
        let code = Code {
            dir: &product,
            index: &index_file,
            base: &run.base,
        };
        // What is there now stays under a ref, edits by hand included.
        let found = State {
            tree: code.snapshot(&format!("run-{}/mixed-{}", run.id, last.id))?,
            head: git(&product, &["rev-parse", "HEAD"])?,
            index: git(&product, &["write-tree"])?,
        };
        code.restore_state(&run.branch, &should, &found)
            .context("运行副本还没能还原")?;
        self.store.event(last.id, "mended", json!({}))
    }

    /// The first build cache of this workflow and product that no other run is
    /// using, and the lock that keeps it this way.
    fn take_cache(&self, key: &str) -> Result<(PathBuf, File)> {
        let mut number = 1;
        loop {
            let name = match number {
                1 => key.to_owned(),
                _ => format!("{key}-{number}"),
            };
            let dir = self.home.join("cache").join(name);
            if let Some(lock) = store::try_acquire(&dir.with_extension("lock"))? {
                fs::create_dir_all(&dir)?;
                return Ok((dir, lock));
            }
            number += 1;
        }
    }

    /// Executes nodes until the run finishes or needs the user.
    /// The caller holds the run's lock.
    fn advance(&self, id: i64, start: StartAt, report: &dyn Fn(&str)) -> Result<()> {
        bind_children()?;
        let run = self.run(id)?;
        let key = fingerprint(format!("{}\n{}", run.workflow, run.product).as_bytes())?;
        let (cache, _cache_lock) = self.take_cache(&key[..12])?;
        let mut session = Session {
            run,
            workflow: self.workflow(id)?,
            dir: self.run_dir(id),
            product: self.product(id),
            cache,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.store.watch_stop(id, &session.cancel)?;
        let mut start = start;
        // A review may change the plan, so the definition is read again after
        // one.
        while let Some(failed) = self.drive(&session, start, report)? {
            let wait = self.review(&session, failed, report)?;
            if session.cancel.load(Ordering::Relaxed) {
                return self.store.set_run(id, RunStatus::Stopped, None);
            }
            if wait.is_some() {
                return self.store.set_run(id, RunStatus::Waiting, wait);
            }
            session.workflow = self.workflow(id)?;
            start = StartAt::Next;
        }
        Ok(())
    }

    /// Executes nodes under one definition, until the run has to end or the
    /// plan is to be reviewed, and then returns the failed step.
    fn drive(&self, session: &Session, start: StartAt, report: &dyn Fn(&str)) -> Result<Option<i64>> {
        let id = session.run.id;
        let mut next = match start {
            StartAt::Resume => self.take_up(session)?,
            StartAt::Next => None,
            // A changed definition may start a list over, and then the records
            // alone say what comes first.
            StartAt::Rerun(target) => {
                let steps = self.active_steps(id)?;
                (self.current_item(&session.workflow, &target.node, &steps)? == target.item)
                    .then(|| -> Result<_> {
                        Ok(Next::Run(PlannedStep {
                            node: session.workflow.node(&target.node)?,
                            trigger: Trigger::Rerun,
                            cause: target.cause,
                            redo: None,
                        }))
                    })
                    .transpose()?
            }
        };
        let (status, wait) = loop {
            let wait = match next.take().map_or_else(|| self.next(session), Ok)? {
                Next::Run(task) => self.step(session, task, report)?,
                Next::Review(failed) => return Ok(Some(failed)),
                Next::Wait(wait) => Some(wait),
                Next::Done => break (RunStatus::Done, None),
            };
            if session.cancel.load(Ordering::Relaxed) {
                break (RunStatus::Stopped, None);
            }
            if wait.is_some() {
                break (RunStatus::Waiting, wait);
            }
        };
        self.store.set_run(id, status, wait)?;
        Ok(None)
    }

    /// What to run first when continuing, if the records alone would only say
    /// to wait.
    fn take_up<'a>(&self, session: &'a Session) -> Result<Option<Next<'a>>> {
        let Some(last) = self.active_steps(session.run.id)?.pop() else {
            return Ok(None);
        };
        let node = session.workflow.node(&last.node)?;
        Ok(match last.status {
            StepStatus::Interrupted => Some(Next::Run(PlannedStep {
                node,
                trigger: last.trigger,
                cause: last.cause,
                redo: Some(last),
            })),
            StepStatus::Failed if node.on_fail.is_none() => Some(Next::Run(PlannedStep {
                node,
                trigger: Trigger::Retry,
                cause: None,
                redo: None,
            })),
            _ => None,
        })
    }

    fn next<'a>(&self, session: &'a Session) -> Result<Next<'a>> {
        let steps = self.active_steps(session.run.id)?;
        if let Some(last) = steps.last() {
            if last.status == StepStatus::Passed && last.ending.is_some() {
                return Ok(Next::Done);
            }
            let node = session.workflow.node(&last.node)?;
            match last.status {
                StepStatus::Waiting => return Ok(Next::Wait(Wait::Confirm)),
                StepStatus::Failed => {
                    let (Some(back), Some((used, allowed))) = (&node.on_fail, loops(node, &steps))
                    else {
                        return Ok(Next::Wait(Wait::Failed));
                    };
                    if used >= allowed {
                        return Ok(Next::Wait(Wait::Exhausted));
                    }
                    // Failing again is a reason to look at the plan, except
                    // where a person said what to change.
                    if session.workflow.replan
                        && node.kind != Kind::Human
                        && used > 0
                        && !self.store.reviewed(last.id)?
                    {
                        return Ok(Next::Review(last.id));
                    }
                    return Ok(Next::Run(PlannedStep {
                        node: session.workflow.node(&back.goto)?,
                        trigger: Trigger::Back,
                        cause: Some(last.id),
                        redo: None,
                    }));
                }
                _ => {}
            }
        }
        // A result holds only while it is newer than everything it was based
        // on, so redoing a node also redoes the nodes after it.
        let mut settled: BTreeMap<&str, i64> = BTreeMap::new();
        for node in session.workflow.order() {
            let sources: Option<Vec<i64>> = session
                .workflow
                .sources(node)
                .iter()
                .map(|id| settled.get(id).copied())
                .collect();
            // Inside a loop, only what was done for the item at hand counts.
            let item = self.current_item(&session.workflow, &node.id, &steps)?;
            let latest = steps.iter().rfind(|s| {
                s.node == node.id && item.as_ref().is_none_or(|item| s.item.as_ref() == Some(item))
            });
            match (sources, latest) {
                (Some(sources), Some(step))
                    if step.status == StepStatus::Passed
                        && sources.iter().all(|source| *source < step.id) =>
                {
                    settled.insert(&node.id, step.id);
                }
                _ => {
                    return Ok(Next::Run(PlannedStep {
                        node,
                        trigger: Trigger::Forward,
                        cause: self.owed_failure(session, node, &steps)?,
                        redo: None,
                    }));
                }
            }
        }
        Ok(Next::Done)
    }

    /// A new plan may send a failure further back than the node that used to
    /// fix it. That node is still told of the failure when its turn comes.
    fn owed_failure(&self, session: &Session, node: &Node, steps: &[Step]) -> Result<Option<i64>> {
        if !session.workflow.replan {
            return Ok(None);
        }
        let Some(failed) = steps
            .iter()
            .rev()
            .find_map(|s| s.cause)
            .and_then(|cause| steps.iter().find(|s| s.id == cause))
        else {
            return Ok(None);
        };
        // The node that failed has run since, so the failure is dealt with.
        if steps.iter().any(|s| s.node == failed.node && s.id > failed.id) {
            return Ok(None);
        }
        let goto = |workflow: &Workflow| {
            let back = workflow.node(&failed.node).ok()?.on_fail.as_ref()?;
            Some(back.goto.clone())
        };
        let original = goto(&self.definition(session.run.id, 1)?);
        Ok((original.as_deref() == Some(node.id.as_str()) && goto(&session.workflow) != original)
            .then_some(failed.id))
    }

    /// Runs one node and records it. Returns why the run has to wait if the
    /// node needs the user or was cut short.
    fn step(
        &self,
        session: &Session,
        task: PlannedStep,
        report: &dyn Fn(&str),
    ) -> Result<Option<Wait>> {
        let run = &session.run;
        let node = task.node;
        let item =
            self.current_item(&session.workflow, &node.id, &self.active_steps(run.id)?)?;
        let mut inputs = Vec::new();
        for name in &node.reads {
            inputs.push(
                self.input(session, name, item.as_ref())?
                    .with_context(|| format!("还没有产出 {name}"))?,
            );
        }
        let mut notices = Vec::new();
        if let Some(cause) = task.cause {
            let steps = self.steps(run.id)?;
            let step = steps
                .iter()
                .find(|s| s.id == cause)
                .context("找不到打回的记录")?;
            let failed = session.workflow.node(&step.node)?;
            notices.push(self.sent_back(&session.workflow, &steps, step)?);
            for name in failed.on_fail.iter().flat_map(|back| &back.send) {
                // A node that failed early may not have produced everything.
                if let Some(input) = self.input(session, name, item.as_ref())? {
                    inputs.push(Input {
                        feedback: true,
                        ..input
                    });
                }
            }
        }
        if let Some(redo) = &task.redo {
            notices.push(format!(
                "上一次执行没有做完（{}）。当前目录可能有未完成的改动，检查后在其上继续。",
                redo.reason
            ));
        }
        let index = session.dir.join("index");
        let code = Code {
            dir: &session.product,
            index: &index,
            base: &run.base,
        };
        let definition = fingerprint(session.workflow.node_text(node)?.as_bytes())?;
        // All that the conversation of a step rests on.
        let given = fingerprint(
            json!([
                definition,
                item,
                inputs.iter().map(|i| (&i.name, &i.fingerprint)).collect::<Vec<_>>()
            ])
            .to_string()
            .as_bytes(),
        )?;
        let count = self.steps(run.id)?.len() + 1;
        let name = format!("run-{}/{count}-before", run.id);
        let before = code.snapshot(&name)?;
        record_git_state(&session.product, &name)?;
        let human = node.kind == Kind::Human;
        let step = self.store.add_step(
            &NewStep {
                run: run.id,
                node: &node.id,
                trigger: task.trigger,
                cause: task.cause,
                status: if human {
                    StepStatus::Waiting
                } else {
                    StepStatus::Running
                },
                definition: &definition,
                before: &before,
                item: item.as_ref(),
            },
            &inputs,
        )?;
        let dir = self.step_dir(run.id, step);
        fs::create_dir_all(dir.join("outputs"))?;
        let place = item
            .as_ref()
            .map_or_else(String::new, |item| format!(" · {}", item.label()));
        if human {
            report(&format!("{} · 等你处理{place}", node.title));
            return Ok(Some(Wait::Confirm));
        }
        report(&format!("{} · 开始{place}", node.title));

        let mut agent = agent::Report::default();
        let result = if node.kind == Kind::Agent {
            let all_steps = self.steps(run.id)?;
            let prompt = prompt::task(
                &session.workflow,
                node,
                &session.product,
                &inputs,
                &all_steps,
                &notices,
                item.as_ref(),
            )?;
            let talk = Talk {
                prompt: &prompt,
                resume: self.cut_talk(task.redo.as_ref(), &given)?,
                given: &given,
            };
            self.run_agent(session, node, step, &inputs, &talk, &mut agent, report)
        } else {
            self.run_commands(session, node, step, &inputs, report)
        };
        let name = format!("run-{}/{count}-after", run.id);
        let mut after = code.snapshot(&name)?;
        if !node.writes && after != before {
            // Kept, and noted so it can be traced to this step.
            self.store.event(
                step,
                "unexpected_changes",
                json!({"files": code.changed(&before, &after)?}),
            )?;
        }
        // A round that did worse than the best is undone here, so that the
        // branch holds the best one even if the run stops at this step.
        let result = result.and_then(|mut verdict| {
            if !verdict.passed
                && let Some(said) = self
                    .keep_best(session, node, step, &code, &after)
                    .context("还原到最好的一轮失败")?
            {
                verdict.reason = format!("{}；{said}", verdict.reason);
                after = code.snapshot(&name)?;
            }
            Ok(verdict)
        });
        record_git_state(&session.product, &name)?;
        if node.writes {
            let file = dir.join("outputs").join(format!("{CHANGES}.patch"));
            code.changes(&after, &file)?;
            self.output(step, CHANGES, &file)?;
        }
        let (status, reason) = match &result {
            Ok(v) if v.passed => (StepStatus::Passed, String::new()),
            Ok(v) => (StepStatus::Failed, v.reason.clone()),
            Err(error) => (StepStatus::Interrupted, format!("{error:#}")),
        };
        let ending = result.as_ref().ok().and_then(|v| v.ending.as_ref());
        self.store.finish_step(
            step,
            &Finish {
                status,
                reason: &reason,
                ending,
                after: &after,
                denied: json!(agent.denied),
                usage: match node.kind {
                    Kind::Agent => agent.usage_json(),
                    _ => json!({}),
                },
            },
        )?;
        report(format!("{} · {} {reason}", node.title, status.as_str()).trim_end());
        if let Some(ending) = ending {
            report(&format!("{} · 结束运行：{}", node.title, ending.conclusion));
        }
        Ok(match status {
            StepStatus::Interrupted if agent.extra_usage => Some(Wait::ExtraUsage),
            StepStatus::Interrupted => Some(Wait::Interrupted),
            _ => None,
        })
    }

    /// The conversation of a step that was cut off, if its CLI kept one and it
    /// was about the same thing, with what to say in it to go on.
    fn cut_talk(&self, cut: Option<&Step>, given: &str) -> Result<Option<(String, String)>> {
        let Some(cut) = cut else { return Ok(None) };
        Ok(self
            .store
            .last_event(cut.id, SESSION)?
            .filter(|kept| kept["given"] == given)
            .and_then(|kept| kept["id"].as_str().map(str::to_owned))
            .map(|id| {
                let text = format!(
                    "上一次执行中断了（{}）。从停下的地方接着做，已经做完的不要重做。\
                     当时还在运行的命令和后台任务都已结束，结果没记下来的要重新核对。",
                    cut.reason
                );
                (id, text)
            }))
    }

    fn run_agent(
        &self,
        session: &Session,
        node: &Node,
        step: i64,
        inputs: &[Input],
        talk: &Talk,
        agent: &mut agent::Report,
        report: &dyn Fn(&str),
    ) -> Result<Verdict> {
        let dir = self.step_dir(session.run.id, step);
        let commands = node
            .commands
            .iter()
            .map(|name| Ok((name.as_str(), session.argv(name, inputs, &BTreeMap::new())?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let setup = session.workflow.agent(node)?;
        // A card tells the list's current item, or failing one the latest call.
        let doing = RefCell::new(None::<String>);
        let system = prompt::system_for(node, Some(&setup), &commands);
        let env = session.env()?;
        let mut run = |prompt: &str, kept: Kept| {
            fs::write(dir.join("prompt.md"), prompt)?;
            let job = agent::Job {
                emit: &|kind, mut payload| {
                    if kind == TASKS {
                        let task = progress::current_task(&payload);
                        if let Some(task) = &task {
                            let _ = self.store.set_activity(step, task);
                        }
                        doing.replace(task);
                    }
                    if kind == SESSION {
                        payload["given"] = json!(talk.given);
                    }
                    self.store.event(step, kind, payload)
                },
                executor: &setup.executor,
                model: &setup.model,
                effort: &setup.effort,
                service_tier: &setup.service_tier,
                writes: node.writes,
                schema: agent::schema(node),
                product: &session.product,
                dir: &dir,
                system: &system,
                prompt,
                commands: commands.clone(),
                env: &env,
                readable: inputs.iter().map(|i| i.path.clone()).collect(),
                isolate_workflows: !node.writes,
                allowed_files: node.files.clone(),
                allow_extra_usage: session.run.allow_extra_usage,
                session: kept,
                limit: session.limit(node),
            };
            agent::run(&job, agent, &mut |text| {
                report(&format!("{} · {text}", node.title));
                // Progress is only for display, so failing to save it must
                // not end the step.
                let _ = self
                    .store
                    .set_activity(step, doing.borrow().as_deref().unwrap_or(text));
            })
        };
        match &talk.resume {
            Some((id, text)) => {
                // Noted again here, should this one be cut off as well.
                self.store
                    .event(step, SESSION, json!({"id": id, "given": talk.given}))?;
                match run(text, Kept::Resumed(id)) {
                    Err(error) if session_gone(&error) => {
                        self.store.event(
                            step,
                            "notice",
                            json!({"message": "上次的会话已经不在，重新开始这一步"}),
                        )?;
                        run(talk.prompt, Kept::Kept)
                    }
                    ended => ended,
                }
            }
            None => run(talk.prompt, Kept::Kept),
        }?;
        let Some(outputs) = &agent.outputs else {
            return Ok(Verdict::failed("没有交出产出".into()));
        };
        let dir = dir.join("outputs");
        let mut refused = None;
        for (name, give) in &node.gives {
            if let Give::Items { .. } = give {
                let listed = each::delivered(&outputs[name])?;
                if listed.is_empty() {
                    refused.get_or_insert(format!("清单 {name} 是空的"));
                    continue;
                }
                let file = dir.join(format!("{name}.md"));
                fs::write(&file, listed)?;
                self.output(step, name, &file)?;
                continue;
            }
            let text = outputs[name].as_str().context("交付的内容格式有误")?;
            let file = if let Give::Image { .. } = give {
                match picture::deliver(&session.product, text, &dir, name) {
                    Ok(file) => file,
                    Err(error) => {
                        refused.get_or_insert(format!("产出 {name}：{error:#}"));
                        continue;
                    }
                }
            } else {
                let file = dir.join(format!("{name}.md"));
                fs::write(&file, text)?;
                file
            };
            self.output(step, name, &file)?;
        }
        if let Some(reason) = refused {
            return Ok(Verdict::failed(reason));
        }
        Ok(Verdict::of(node, |name| {
            outputs.get(name).and_then(Value::as_str).unwrap_or_default()
        }))
    }

    fn run_commands(
        &self,
        session: &Session,
        node: &Node,
        step: i64,
        inputs: &[Input],
        report: &dyn Fn(&str),
    ) -> Result<Verdict> {
        let dir = self.step_dir(session.run.id, step).join("outputs");
        let path = dir.join(format!("{LOG}.txt"));
        // Where the commands are told to write what the node hands over.
        let own: BTreeMap<String, PathBuf> = node
            .gives
            .iter()
            .map(|(name, give)| {
                let extension = match give {
                    Give::Number { .. } | Give::Items { .. } => "txt",
                    _ => "png",
                };
                (format!("{}.{name}", node.id), dir.join(format!("{name}.{extension}")))
            })
            .collect();
        let mut log = File::create(&path)?;
        let env = session.env()?;
        let mut verdict = Ok(Verdict::passed());
        for name in &node.run {
            let argv = session.argv(name, inputs, &own)?;
            report(&format!("{} · {name}", node.title));
            self.store.set_activity(step, name)?;
            writeln!(log, "$ {}", argv.join(" "))?;
            let mut cmd = command(&argv[0]);
            subscription_env(cmd.args(&argv[1..]).envs(&env));
            self.store
                .event(step, "command_start", json!({"name":name,"log":path}))?;
            let result = run_logged(cmd, &session.product, &log, &session.limit(node));
            self.store.event(
                step,
                "command_end",
                json!({"name":name,
                "code":result.as_ref().ok().and_then(|s|s.code()),
                "error":result.as_ref().err().map(|e|format!("{e:#}"))}),
            )?;
            match result {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    let code = status.code().unwrap_or(-1);
                    writeln!(log, "退出码 {code}")?;
                    verdict = if code == UNTESTED_EXIT {
                        Err(anyhow::anyhow!("{name} 没测成（退出码 {code}）"))
                    } else {
                        Ok(Verdict::failed(format!("{name} 退出码 {code}")))
                    };
                    break;
                }
                Err(error) => {
                    writeln!(log, "{error:#}")?;
                    verdict = Err(error.context(name.clone()));
                    break;
                }
            }
        }
        self.output(step, LOG, &path)?;
        for (name, give) in &node.gives {
            let written = &own[&format!("{}.{name}", node.id)];
            let kept = match give {
                Give::Number { .. } => score::read(written).map(|_| written.clone()),
                Give::Items { .. } => each::written(written),
                _ => picture::keep(written),
            };
            match kept {
                Ok(file) => self.output(step, name, &file)?,
                // Passing without it means the test did not happen. A command
                // that already failed owes nothing.
                Err(error) => {
                    if matches!(&verdict, Ok(v) if v.passed) {
                        verdict = Err(error.context(format!("产出 {name} 没测成")));
                    }
                }
            }
        }
        verdict
    }

    fn output(&self, step: i64, name: &str, path: &Path) -> Result<()> {
        self.store
            .add_output(step, name, path, &fingerprint(&fs::read(path)?)?)
    }
}

/// What an agent step is told.
struct Talk<'a> {
    /// The whole task, for a conversation of its own.
    prompt: &'a str,
    /// The conversation to go on with instead, and what to say in it.
    resume: Option<(String, String)>,
    /// Identifies what the step was given.
    given: &'a str,
}

/// Retain the real index and any commits made by workflow commands too.
fn record_git_state(dir: &Path, name: &str) -> Result<()> {
    let index = git(dir, &["write-tree"])?;
    git(
        dir,
        &["update-ref", &format!("refs/weft/{name}-index"), &index],
    )?;
    git(
        dir,
        &["update-ref", &format!("refs/weft/{name}-head"), "HEAD"],
    )?;
    Ok(())
}

fn git_state(dir: &Path, prefix: &str) -> Result<(String, String)> {
    Ok((
        git(dir, &["rev-parse", "--verify", &format!("{prefix}-head")])?,
        git(dir, &["rev-parse", "--verify", &format!("{prefix}-index")])?,
    ))
}

impl Session {
    fn limit(&self, node: &Node) -> Limit {
        let minutes = node.timeout_minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES);
        Limit {
            cancel: self.cancel.clone(),
            timeout: Duration::from_secs(minutes * 60),
        }
    }

    fn env(&self) -> Result<BTreeMap<String, String>> {
        self.workflow
            .env
            .iter()
            .map(|(name, value)| {
                Ok((name.clone(), fill(value, |r| self.value(r, &[], &BTreeMap::new()))?))
            })
            .collect()
    }

    /// `own` are the files the node's commands are to write.
    fn argv(
        &self,
        name: &str,
        inputs: &[Input],
        own: &BTreeMap<String, PathBuf>,
    ) -> Result<Vec<String>> {
        self.workflow.commands[name]
            .iter()
            .map(|arg| fill(arg, |r| self.value(r, inputs, own)))
            .collect()
    }

    /// What a `{reference}` in a command stands for: always a path.
    fn value(
        &self,
        name: &str,
        inputs: &[Input],
        own: &BTreeMap<String, PathBuf>,
    ) -> Result<String> {
        let input = inputs.iter().find(|i| i.name == name).map(|i| &i.path);
        let path = own.get(name).or(input).unwrap_or(&self.cache);
        Ok(path.to_str().context("路径编码错误")?.to_owned())
    }
}

/// The first line of a requirement, enough to recognise a run.
fn requirement_summary(text: &str) -> Result<&str> {
    text.lines()
        .map(|line| line.trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
        .context("需求是空的")
}

/// Loads a workflow and makes sure it could run now. Everything missing is
/// reported at once. Conditions on the product are checked when it is given.
pub fn check(workflow: &Path, product: Option<&Path>) -> Result<Workflow> {
    let workflow = Workflow::load(&std::path::absolute(workflow)?)?;
    let mut missing = agent::missing(&workflow)?;
    if let Some(product) = product {
        missing.extend(missing_in(&workflow, product)?);
    }
    if !missing.is_empty() {
        bail!("缺少前置条件：\n- {}", missing.join("\n- "));
    }
    Ok(workflow)
}

fn missing_in(workflow: &Workflow, product: &Path) -> Result<Vec<String>> {
    let mut missing = Vec::new();
    if git(product, &["rev-parse", "--verify", "HEAD"]).is_err() {
        missing.push("产品目录需要是至少有一次提交的 Git 仓库".into());
        return Ok(missing);
    }
    let root = crate::sys::git_root(product)?;
    let files: BTreeSet<_> = workflow.nodes.iter().flat_map(|n| &n.files).collect();
    for name in files {
        if files::target(&root, name).is_err()
            || git(&root, &["cat-file", "-e", &format!("HEAD:{name}")]).is_err()
        {
            missing.push(format!("产品仓库的最近一次提交里没有 {name}"));
        }
    }
    for condition in &workflow.requires {
        let met = subscription_env(&mut command(&condition.run[0]))
            .args(&condition.run[1..])
            .current_dir(&root)
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|output| output.status.success());
        if !met {
            missing.push(format!("{}：{}", condition.name, condition.fix));
        }
    }
    Ok(missing)
}

/// How often a node has sent the run back and how often it may. Inside a loop
/// over a list both are counted for the item the loop is at.
pub fn loops(node: &Node, steps: &[Step]) -> Option<(u64, u64)> {
    let back = node.on_fail.as_ref()?;
    let active = || steps.iter().filter(|s| !s.superseded);
    let item = active()
        .rfind(|s| s.node == node.id)
        .and_then(|own| own.item.as_ref())
        .and_then(|own| {
            active().rev().find_map(|s| s.item.as_ref().filter(|i| i.each == own.each))
        });
    let own: BTreeMap<i64, u64> = active()
        .filter(|s| s.node == node.id && s.item.as_ref() == item)
        .map(|s| (s.id, s.more))
        .collect();
    // Taking up an interrupted step again repeats its cause.
    let used: BTreeSet<i64> = steps
        .iter()
        .filter(|s| !s.superseded)
        .filter_map(|s| s.cause)
        .filter(|cause| own.contains_key(cause))
        .collect();
    Some((used.len() as u64, back.max + own.values().sum::<u64>()))
}

/// Nodes in the order they run, each with its latest step.
pub fn progress<'a>(
    workflow: &'a Workflow,
    steps: &'a [Step],
) -> Vec<(&'a Node, Option<&'a Step>)> {
    workflow
        .order()
        .into_iter()
        .map(|node| {
            (
                node,
                steps.iter().rfind(|s| !s.superseded && s.node == node.id),
            )
        })
        .collect()
}

/// Usage summed over steps. Steps without a figure count as zero.
#[derive(Default, serde::Serialize)]
pub struct Total {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// What the steps would have cost at API list prices.
    pub cost: f64,
}

impl Total {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn add(&mut self, other: &Total) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost += other.cost;
    }

    /// The figures stored for one step, zero where they are missing.
    pub fn of(usage: &Value) -> Self {
        Self {
            input: usage["input"].as_u64().unwrap_or(0),
            output: usage["output"].as_u64().unwrap_or(0),
            cache_read: usage["cache_read"].as_u64().unwrap_or(0),
            cache_write: usage["cache_write"].as_u64().unwrap_or(0),
            cost: usage["cost"].as_f64().unwrap_or(0.),
        }
    }
}

fn total(steps: &[Step]) -> Total {
    let mut total = Total::default();
    for step in steps {
        total.add(&Total::of(&step.usage));
    }
    total
}
