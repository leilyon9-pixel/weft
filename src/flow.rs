//! Runs a workflow against a product repository, one node at a time. What each
//! node read and produced is recorded, so the next node to run follows from
//! the records alone.

use crate::{
    project::{command, create_worktree, data_dir, git},
    runner::{Limit, run_logged},
};
use anyhow::{Context as _, Result, bail};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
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
use definition::{CHANGES, LOG, REQUIREMENT, fill, split_ref};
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
    Run(&'a Node, Trigger),
    Wait(Wait),
    Done,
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
        let definition = Workflow::load(&source)?;
        let product = PathBuf::from(git(product, &["rev-parse", "--show-toplevel"])?);
        let base = git(&product, &["rev-parse", "--verify", "HEAD"])
            .context("产品仓库需要至少一次 Git 提交")?;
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
        self.advance(id, report)?;
        Ok(id)
    }

    /// Executes nodes until the run finishes or needs the user. The caller
    /// holds the lock.
    fn advance(&self, id: i64, report: &dyn Fn(&str)) -> Result<()> {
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
        loop {
            match self.next(&session)? {
                Next::Run(node, trigger) => {
                    if let Some(wait) = self.step(&session, node, trigger, report)? {
                        return self.store.set_run(id, RunStatus::Waiting, Some(wait));
                    }
                }
                Next::Wait(wait) => {
                    return self.store.set_run(id, RunStatus::Waiting, Some(wait));
                }
                Next::Done => return self.store.set_run(id, RunStatus::Done, None),
            }
        }
    }

    fn next<'a>(&self, session: &'a Session) -> Result<Next<'a>> {
        let steps = self.steps(session.run.id)?;
        if steps.last().is_some_and(|s| s.status == StepStatus::Failed) {
            return Ok(Next::Wait(Wait::Failed));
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
                _ if node.kind == Kind::Human => return Ok(Next::Wait(Wait::Confirm)),
                _ => return Ok(Next::Run(node, Trigger::Forward)),
            }
        }
        Ok(Next::Done)
    }

    /// Runs one node and records it. Returns why the run has to wait if the
    /// node was cut short.
    fn step(
        &self,
        session: &Session,
        node: &Node,
        trigger: Trigger,
        report: &dyn Fn(&str),
    ) -> Result<Option<Wait>> {
        let run = &session.run;
        let inputs = node
            .reads
            .iter()
            .map(|name| self.input(session, name))
            .collect::<Result<Vec<_>>>()?;
        let index = session.dir.join("index");
        let code = Code {
            dir: &session.product,
            index: &index,
            base: &run.base,
        };
        let count = self.steps(run.id)?.len() + 1;
        let before = code.snapshot(&format!("run-{}/{count}-before", run.id))?;
        let step = self.store.add_step(
            &NewStep {
                run: run.id,
                node: &node.id,
                trigger,
                definition: &fingerprint(session.workflow.node_text(node)?.as_bytes())?,
                before: &before,
            },
            &inputs,
        )?;
        report(&format!("{} · 开始", node.title));
        let dir = self.step_dir(run.id, step);
        fs::create_dir_all(dir.join("outputs"))?;

        let mut agent = agent::Report::default();
        let result = match node.kind {
            Kind::Agent => self.run_agent(session, node, step, &inputs, &mut agent, report),
            Kind::Command => self.run_commands(session, node, step, &inputs, report),
            Kind::Human => bail!("人工节点不由引擎执行"),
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
                    Kind::Agent => json!(agent.usage),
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
        agent: &mut agent::Report,
        report: &dyn Fn(&str),
    ) -> Result<Verdict> {
        let workflow = &session.workflow;
        let dir = self.step_dir(session.run.id, step);
        let task = prompt::task(
            workflow,
            node,
            &session.product,
            inputs.iter().map(|i| (i.name.as_str(), i.path.as_path())),
        )?;
        fs::write(dir.join("prompt.md"), &task)?;
        let commands = node
            .commands
            .iter()
            .map(|name| Ok((name.as_str(), session.argv(name, inputs)?)))
            .collect::<Result<_>>()?;
        agent::run(
            &agent::Job {
                node,
                agent: workflow.agent(node)?,
                product: &session.product,
                dir: &dir,
                system: &prompt::system(node),
                prompt: &task,
                commands,
                env: &session.env()?,
                readable: inputs.iter().map(|i| i.path.clone()).collect(),
                allow_extra_usage: false,
                limit: session.limit(node),
            },
            agent,
            |text| {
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

    /// The latest version of an output within this run.
    fn input(&self, session: &Session, name: &str) -> Result<Input> {
        if name == REQUIREMENT {
            let path = session.dir.join("requirement.md");
            return Ok(Input {
                name: name.into(),
                from_step: None,
                fingerprint: fingerprint(&fs::read(&path)?)?,
                path,
            });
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
                return Ok(Input {
                    name: name.into(),
                    from_step: Some(step.id),
                    path: found.path,
                    fingerprint: found.fingerprint,
                });
            }
        }
        bail!("还没有产出 {name}")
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

/// Problems that would stop this workflow from running, all at once.
pub fn check(workflow: &Path) -> Result<Workflow> {
    Workflow::load(&std::path::absolute(workflow)?)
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

/// What the recorded steps would have cost at API list prices.
pub fn cost(steps: &[Step]) -> f64 {
    steps.iter().filter_map(|s| s.usage["cost"].as_f64()).sum()
}
