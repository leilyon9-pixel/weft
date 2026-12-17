//! Runs a workflow against a product repository, one node at a time. What each
//! node read and produced is recorded, so the next node to run follows from
//! the records alone.

use crate::{
    files,
    project::{command, create_worktree, data_dir, git},
    runner::{Limit, bind_children, run_logged},
};
use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use std::{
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
mod code;
mod definition;
mod prompt;
mod store;
#[cfg(test)]
mod tests;

use code::{Code, fingerprint};
use definition::{CHANGES, COMMENT, LOG, REQUIREMENT, fill, split_ref};
use store::{Finish, NewStep, Store};

pub use definition::{Kind, Node, Workflow};
pub use prompt::tail;
pub use store::{Input, Output, Run, RunStatus, Step, StepStatus, Trigger, Wait};

const DEFAULT_TIMEOUT_MINUTES: u64 = 60;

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

enum Next<'a> {
    Run(Task<'a>),
    Wait(Wait),
    Done,
}

/// One execution of a node, and why it happens.
struct Task<'a> {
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
}
impl Verdict {
    fn passed() -> Self {
        Self {
            passed: true,
            reason: String::new(),
        }
    }
    fn failed(reason: String) -> Self {
        Self {
            passed: false,
            reason,
        }
    }
}

impl Flow {
    pub fn open() -> Result<Self> {
        let home = match std::env::var_os("PINODE_FLOW_HOME") {
            Some(home) => PathBuf::from(home),
            None => data_dir()?,
        };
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

    pub fn inputs(&self, step: i64) -> Result<Vec<Input>> {
        self.store.inputs(step)
    }

    pub fn outputs(&self, step: i64) -> Result<Vec<Output>> {
        self.store.outputs(step)
    }

    /// The definition as this run uses it.
    pub fn workflow(&self, run: i64) -> Result<Workflow> {
        Workflow::load(&self.run_dir(run).join("workflow"))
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
        let source = std::path::absolute(workflow)?;
        let definition = check(&source, Some(product))?;
        let product = PathBuf::from(git(product, &["rev-parse", "--show-toplevel"])?);
        let base = git(&product, &["rev-parse", "HEAD"])?;
        let text = fs::read_to_string(requirement)
            .with_context(|| format!("无法读取需求 {}", requirement.display()))?;
        let summary = text
            .lines()
            .map(|line| line.trim_start_matches('#').trim())
            .find(|line| !line.is_empty())
            .context("需求是空的")?;

        let _lock = self.store.lock()?;
        let id = self.store.next_run_id()?;
        let branch = format!("pinode/run-{id}");
        git(&product, &["branch", &branch, &base])?;
        let dir = self.run_dir(id);
        let nodes = dir.join("workflow/nodes");
        fs::create_dir_all(&nodes)?;
        fs::copy(
            source.join("workflow.json"),
            dir.join("workflow/workflow.json"),
        )?;
        for node in &definition.nodes {
            let name = format!("{}.md", node.id);
            fs::copy(source.join("nodes").join(&name), nodes.join(&name))?;
        }
        fs::write(dir.join("requirement.md"), &text)?;
        create_worktree(&product, &self.product(id), &base)?;
        git(&self.product(id), &["switch", "--quiet", &branch])?;
        self.store.add_run(
            id,
            &definition.name,
            &source,
            &product,
            summary,
            &base,
            &branch,
        )?;
        report(&format!("运行 #{id} · {}", definition.name));
        if !git(&product, &["status", "--porcelain"])?.is_empty() {
            report("产品仓库有未提交的改动，这次运行看不到它们");
        }
        self.advance(id, false, report)?;
        Ok(id)
    }

    /// Answers the node waiting for the user, then executes the run further.
    pub fn decide(&self, id: i64, pass: bool, note: &str, report: &dyn Fn(&str)) -> Result<()> {
        let _lock = self.store.lock()?;
        let run = self.run(id)?;
        if run.status != RunStatus::Waiting || run.wait != Some(Wait::Confirm) {
            bail!("运行 #{id} 现在没有要确认的事");
        }
        if !pass && note.trim().is_empty() {
            bail!("打回时用 --note 写明要改什么");
        }
        let steps = self.steps(id)?;
        let step = steps.last().context("运行没有记录")?;
        let file = self
            .step_dir(id, step.id)
            .join("outputs")
            .join(format!("{COMMENT}.md"));
        fs::write(&file, note)?;
        self.output(step.id, COMMENT, &file)?;
        self.store.finish_step(
            step.id,
            &Finish {
                status: if pass {
                    StepStatus::Passed
                } else {
                    StepStatus::Failed
                },
                reason: if pass { "" } else { "被打回" },
                after: &step.before,
                denied: json!([]),
                usage: json!({}),
            },
        )?;
        self.store.continue_run(id, false)?;
        self.advance(id, false, report)
    }

    /// Continues a run that was cut short, stopped or ran out of attempts.
    pub fn resume(
        &self,
        id: i64,
        more: Option<u64>,
        allow_extra_usage: bool,
        report: &dyn Fn(&str),
    ) -> Result<()> {
        let _lock = self.store.lock()?;
        let run = self.run(id)?;
        match (run.status, run.wait) {
            (RunStatus::Waiting, Some(Wait::Confirm)) => {
                bail!("运行 #{id} 在等你确认，用 flow decide 处理")
            }
            (RunStatus::Waiting | RunStatus::Stopped, _) => {}
            (status, _) => bail!("运行 #{id} {}，不能继续", status.as_str()),
        }
        let workflow = self.workflow(id)?;
        let steps = self.steps(id)?;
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
        self.store.continue_run(id, allow_extra_usage)?;
        self.advance(id, true, report)
    }

    /// Stops a run. One that is executing stops shortly after this returns.
    pub fn stop(&self, id: i64) -> Result<()> {
        match self.run(id)?.status {
            RunStatus::Running => self.store.request_stop(id),
            RunStatus::Waiting => self.store.set_run(id, RunStatus::Stopped, None),
            status => bail!("运行 #{id} {}，不用停止", status.as_str()),
        }
    }

    /// Executes nodes until the run finishes or needs the user. `resuming`
    /// also takes up a step that was cut short or had nowhere to go back to.
    /// The caller holds the lock.
    fn advance(&self, id: i64, resuming: bool, report: &dyn Fn(&str)) -> Result<()> {
        bind_children()?;
        let run = self.run(id)?;
        let key = fingerprint(format!("{}\n{}", run.workflow, run.product).as_bytes())?;
        let cache = self.home.join("cache").join(&key[..12]);
        fs::create_dir_all(&cache)?;
        let session = Session {
            run,
            workflow: self.workflow(id)?,
            dir: self.run_dir(id),
            product: self.product(id),
            cache,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.store.watch_stop(id, &session.cancel)?;
        let mut next = match resuming {
            true => self.take_up(&session)?,
            false => None,
        };
        loop {
            let wait = match next.take().map_or_else(|| self.next(&session), Ok)? {
                Next::Run(task) => self.step(&session, task, report)?,
                Next::Wait(wait) => Some(wait),
                Next::Done => return self.store.set_run(id, RunStatus::Done, None),
            };
            if session.cancel.load(Ordering::Relaxed) {
                return self.store.set_run(id, RunStatus::Stopped, None);
            }
            if wait.is_some() {
                return self.store.set_run(id, RunStatus::Waiting, wait);
            }
        }
    }

    /// What to run first when continuing, if the records alone would only say
    /// to wait.
    fn take_up<'a>(&self, session: &'a Session) -> Result<Option<Next<'a>>> {
        let Some(last) = self.steps(session.run.id)?.pop() else {
            return Ok(None);
        };
        let node = session.workflow.node(&last.node)?;
        Ok(match last.status {
            StepStatus::Interrupted => Some(Next::Run(Task {
                node,
                trigger: last.trigger,
                cause: last.cause,
                redo: Some(last),
            })),
            StepStatus::Failed if node.on_fail.is_none() => Some(Next::Run(Task {
                node,
                trigger: Trigger::Retry,
                cause: None,
                redo: None,
            })),
            _ => None,
        })
    }

    fn next<'a>(&self, session: &'a Session) -> Result<Next<'a>> {
        let steps = self.steps(session.run.id)?;
        if let Some(last) = steps.last() {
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
                    return Ok(Next::Run(Task {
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
            let latest = steps.iter().rfind(|s| s.node == node.id);
            match (sources, latest) {
                (Some(sources), Some(step))
                    if step.status == StepStatus::Passed
                        && sources.iter().all(|source| *source < step.id) =>
                {
                    settled.insert(&node.id, step.id);
                }
                _ => {
                    return Ok(Next::Run(Task {
                        node,
                        trigger: Trigger::Forward,
                        cause: None,
                        redo: None,
                    }));
                }
            }
        }
        Ok(Next::Done)
    }

    /// Runs one node and records it. Returns why the run has to wait if the
    /// node needs the user or was cut short.
    fn step(&self, session: &Session, task: Task, report: &dyn Fn(&str)) -> Result<Option<Wait>> {
        let run = &session.run;
        let node = task.node;
        let mut inputs = Vec::new();
        for name in &node.reads {
            inputs.push(
                self.input(session, name)?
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
            notices.push(format!(
                "“{}”没有通过：{}。当前目录保留着已有的改动，在其上修正。",
                failed.title, step.reason
            ));
            for name in failed.on_fail.iter().flat_map(|back| &back.send) {
                // A node that failed early may not have produced everything.
                if let Some(input) = self.input(session, name)? {
                    inputs.push(Input {
                        feedback: true,
                        ..input
                    });
                }
            }
        }
        if let Some(redo) = &task.redo
            && node.writes
        {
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
        let count = self.steps(run.id)?.len() + 1;
        let name = format!("run-{}/{count}-before", run.id);
        let mut before = code.snapshot(&name)?;
        if let Some(redo) = &task.redo
            && redo.after.is_empty()
            && !node.writes
            && before != redo.before
        {
            // The process died before it could undo what the node changed.
            code.restore(&redo.before)?;
            before = code.snapshot(&name)?;
        }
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
                definition: &fingerprint(session.workflow.node_text(node)?.as_bytes())?,
                before: &before,
            },
            &inputs,
        )?;
        let dir = self.step_dir(run.id, step);
        fs::create_dir_all(dir.join("outputs"))?;
        if human {
            report(&format!("{} · 等你处理", node.title));
            return Ok(Some(Wait::Confirm));
        }
        report(&format!("{} · 开始", node.title));

        let mut agent = agent::Report::default();
        let result = if node.kind == Kind::Agent {
            let prompt =
                prompt::task(&session.workflow, node, &session.product, &inputs, &notices)?;
            self.run_agent(session, node, step, &inputs, &prompt, &mut agent, report)
        } else {
            self.run_commands(session, node, step, &inputs, report)
        };
        let after = code.snapshot(&format!("run-{}/{count}-after", run.id))?;
        let strayed = !node.writes && after != before;
        if strayed {
            code.restore(&before)?;
        }
        let verdict = match result {
            Ok(_) if strayed => Ok(Verdict::failed(
                "这个节点不能修改产品文件，但文件变了。改动已还原".into(),
            )),
            other => other,
        };
        if node.writes {
            let file = dir.join("outputs").join(format!("{CHANGES}.patch"));
            code.changes(&after, &file)?;
            self.output(step, CHANGES, &file)?;
        }
        let (status, reason) = match &verdict {
            Ok(v) if v.passed => (StepStatus::Passed, String::new()),
            Ok(v) => (StepStatus::Failed, v.reason.clone()),
            Err(error) => (StepStatus::Interrupted, format!("{error:#}")),
        };
        self.store.finish_step(
            step,
            &Finish {
                status,
                reason: &reason,
                after: &after,
                denied: json!(agent.denied),
                usage: match node.kind {
                    Kind::Agent => agent.usage_json(),
                    _ => json!({}),
                },
            },
        )?;
        report(format!("{} · {} {reason}", node.title, status.as_str()).trim_end());
        Ok(match status {
            StepStatus::Interrupted if agent.extra_usage => Some(Wait::ExtraUsage),
            StepStatus::Interrupted => Some(Wait::Interrupted),
            _ => None,
        })
    }

    fn run_agent(
        &self,
        session: &Session,
        node: &Node,
        step: i64,
        inputs: &[Input],
        prompt: &str,
        agent: &mut agent::Report,
        report: &dyn Fn(&str),
    ) -> Result<Verdict> {
        let dir = self.step_dir(session.run.id, step);
        fs::write(dir.join("prompt.md"), prompt)?;
        let commands = node
            .commands
            .iter()
            .map(|name| Ok((name.as_str(), session.argv(name, inputs)?)))
            .collect::<Result<_>>()?;
        let setup = session.workflow.agent(node)?;
        agent::run(
            &agent::Job {
                model: &setup.model,
                effort: &setup.effort,
                worker: setup.worker.as_ref(),
                writes: node.writes,
                schema: agent::schema(node),
                product: &session.product,
                dir: &dir,
                system: &prompt::system(node, setup.worker.is_some()),
                prompt,
                commands,
                env: &session.env()?,
                readable: inputs.iter().map(|i| i.path.clone()).collect(),
                allow_extra_usage: session.run.allow_extra_usage,
                limit: session.limit(node),
            },
            agent,
            &mut |text| {
                report(&format!("{} · {text}", node.title));
                // Progress is only for display, so failing to save it must
                // not end the step.
                let _ = self.store.set_activity(step, text);
            },
        )?;
        let Some(outputs) = &agent.outputs else {
            return Ok(Verdict::failed("没有交出产出".into()));
        };
        for name in node.gives.keys() {
            let text = outputs[name].as_str().context("交付的内容格式有误")?;
            let file = dir.join("outputs").join(format!("{name}.md"));
            fs::write(&file, text)?;
            self.output(step, name, &file)?;
        }
        Ok(
            match node
                .pass
                .iter()
                .find(|(name, want)| outputs[*name] != **want)
            {
                Some((name, _)) => Verdict::failed(format!(
                    "{name} 是 {}",
                    outputs[name].as_str().unwrap_or_default()
                )),
                None => Verdict::passed(),
            },
        )
    }

    fn run_commands(
        &self,
        session: &Session,
        node: &Node,
        step: i64,
        inputs: &[Input],
        report: &dyn Fn(&str),
    ) -> Result<Verdict> {
        let path = self
            .step_dir(session.run.id, step)
            .join("outputs")
            .join(format!("{LOG}.txt"));
        let mut log = File::create(&path)?;
        let env = session.env()?;
        let mut verdict = Ok(Verdict::passed());
        for name in &node.run {
            let argv = session.argv(name, inputs)?;
            report(&format!("{} · {name}", node.title));
            self.store.set_activity(step, name)?;
            writeln!(log, "$ {}", argv.join(" "))?;
            let mut cmd = command(&argv[0]);
            cmd.args(&argv[1..]).envs(&env);
            match run_logged(cmd, &session.product, &log, &session.limit(node)) {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    let code = status.code().unwrap_or(-1);
                    writeln!(log, "退出码 {code}")?;
                    verdict = Ok(Verdict::failed(format!("{name} 退出码 {code}")));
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
        verdict
    }

    fn output(&self, step: i64, name: &str, path: &Path) -> Result<()> {
        self.store
            .add_output(step, name, path, &fingerprint(&fs::read(path)?)?)
    }

    /// The latest version of an output within this run, if there is one yet.
    fn input(&self, session: &Session, name: &str) -> Result<Option<Input>> {
        if name == REQUIREMENT {
            let path = session.dir.join("requirement.md");
            return Ok(Some(Input {
                name: name.into(),
                from_step: None,
                fingerprint: fingerprint(&fs::read(&path)?)?,
                path,
                feedback: false,
            }));
        }
        let (node, output) = split_ref(name).context("产出引用格式有误")?;
        for step in self.steps(session.run.id)?.iter().rev() {
            if step.node != node {
                continue;
            }
            if let Some(found) = self
                .outputs(step.id)?
                .into_iter()
                .find(|o| o.name == output)
            {
                return Ok(Some(Input {
                    name: name.into(),
                    from_step: Some(step.id),
                    path: found.path,
                    feedback: false,
                    fingerprint: found.fingerprint,
                }));
            }
        }
        Ok(None)
    }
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
            .map(|(name, value)| Ok((name.clone(), fill(value, |r| self.value(r, &[]))?)))
            .collect()
    }

    fn argv(&self, name: &str, inputs: &[Input]) -> Result<Vec<String>> {
        self.workflow.commands[name]
            .iter()
            .map(|arg| fill(arg, |r| self.value(r, inputs)))
            .collect()
    }

    /// What a `{reference}` in a command stands for: always a path.
    fn value(&self, name: &str, inputs: &[Input]) -> Result<String> {
        let path = match inputs.iter().find(|i| i.name == name) {
            Some(input) => &input.path,
            None => &self.cache,
        };
        Ok(path.to_str().context("路径编码错误")?.to_owned())
    }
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
    let root = PathBuf::from(git(product, &["rev-parse", "--show-toplevel"])?);
    let files: BTreeSet<_> = workflow.nodes.iter().flat_map(|n| &n.files).collect();
    for name in files {
        if files::target(&root, name).is_err()
            || git(&root, &["cat-file", "-e", &format!("HEAD:{name}")]).is_err()
        {
            missing.push(format!("产品仓库的最近一次提交里没有 {name}"));
        }
    }
    for condition in &workflow.requires {
        let met = command(&condition.run[0])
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

/// How often a node has sent the run back and how often it may.
pub fn loops(node: &Node, steps: &[Step]) -> Option<(u64, u64)> {
    let back = node.on_fail.as_ref()?;
    let own: BTreeMap<i64, u64> = steps
        .iter()
        .filter(|s| s.node == node.id)
        .map(|s| (s.id, s.more))
        .collect();
    // Taking up an interrupted step again repeats its cause.
    let used: BTreeSet<i64> = steps
        .iter()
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
        .map(|node| (node, steps.iter().rfind(|s| s.node == node.id)))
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

    /// The figures stored for one step, zero where they are missing.
    fn of(usage: &Value) -> Self {
        Self {
            input: usage["input"].as_u64().unwrap_or(0),
            output: usage["output"].as_u64().unwrap_or(0),
            cache_read: usage["cache_read"].as_u64().unwrap_or(0),
            cache_write: usage["cache_write"].as_u64().unwrap_or(0),
            cost: usage["cost"].as_f64().unwrap_or(0.),
        }
    }
}

pub fn total(steps: &[Step]) -> Total {
    let mut total = Total::default();
    for step in steps {
        let usage = Total::of(&step.usage);
        total.input += usage.input;
        total.output += usage.output;
        total.cache_read += usage.cache_read;
        total.cache_write += usage.cache_write;
        total.cost += usage.cost;
    }
    total
}

/// A step's figures split into what its agent used itself and what each of
/// its workers used. The stored figures are the sum of both.
pub fn split(usage: &Value) -> (Total, Vec<(String, Total)>) {
    let workers: Vec<_> = usage["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            (
                w["model"].as_str().unwrap_or_default().to_owned(),
                Total::of(w),
            )
        })
        .collect();
    let mut own = Total::of(usage);
    for (_, w) in &workers {
        own.input = own.input.saturating_sub(w.input);
        own.output = own.output.saturating_sub(w.output);
        own.cache_read = own.cache_read.saturating_sub(w.cache_read);
        own.cache_write = own.cache_write.saturating_sub(w.cache_write);
        own.cost -= w.cost;
    }
    (own, workers)
}

/// What the recorded steps would have cost at API list prices.
pub fn cost(steps: &[Step]) -> f64 {
    total(steps).cost
}
