//! Isolated single-node trial execution and reproducible case export.
//!
//! Trials run in a disposable directory copied from a frozen case snapshot and
//! never mutate the original run database, worktree, branch or approval state.

use super::{
    Verdict,
    Flow, agent,
    code::{export_tree, fingerprint},
    definition::{Agent, Give, Kind, Node, Workflow},
    each,
    picture::{self, picture_at},
    prompt,
    store::{Input, StepStatus},
};
use crate::{effort, runner::Limit, runtime::executor, service_tier};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const CASE_FORMAT: u32 = 1;
const DEFAULT_TRIAL_TIMEOUT_MINUTES: u64 = 30;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseSource {
    pub run: i64,
    pub step: i64,
    pub node: String,
    pub attempt: i64,
    pub before_tree: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseInput {
    pub name: String,
    pub from: String,
    pub file: String,
    pub fingerprint: String,
    pub feedback: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseBaseline {
    pub status: StepStatus,
    pub reason: String,
    pub outputs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseExpect {
    pub passed: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub format: u32,
    pub name: String,
    pub source: CaseSource,
    pub node: Node,
    pub agent: Agent,
    #[serde(default)]
    pub commands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub inputs: Vec<CaseInput>,
    #[serde(default)]
    pub notices: Vec<String>,
    pub baseline: CaseBaseline,
    pub expect: Option<CaseExpect>,
}

pub struct TrialOptions {
    pub case_dir: PathBuf,
    pub body_file: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub service_tier: Option<String>,
    pub timeout_minutes: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BaselineSummary {
    pub status: StepStatus,
    pub passed: bool,
    pub reason: String,
    pub outputs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrialOutcome {
    pub status: StepStatus,
    pub passed: bool,
    pub reason: String,
    pub failure_layer: Option<&'static str>,
    pub outputs: BTreeMap<String, String>,
    pub denied: Vec<String>,
    pub usage: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrialComparison {
    pub same_verdict: bool,
    pub matches_expect: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrialReport {
    pub case_name: String,
    pub node: String,
    pub model: String,
    pub effort: String,
    #[serde(skip_serializing_if = "service_tier::is_follow")]
    pub service_tier: String,
    /// Something the run did differently from what was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<&'static str>,
    pub changed: Vec<&'static str>,
    pub blocked_commands: Vec<String>,
    pub baseline: BaselineSummary,
    pub trial: TrialOutcome,
    pub comparison: TrialComparison,
}

impl Flow {
    /// Exports a step's frozen product snapshot, inputs and baseline outputs
    /// into a self-contained case directory suitable for isolated trials.
    pub fn export_case(
        &self,
        run_id: i64,
        node_id: &str,
        attempt: Option<i64>,
        out_dir: &Path,
    ) -> Result<Case> {
        let workflow = self.workflow(run_id)?;
        let node = workflow.node(node_id)?.clone();
        ensure!(
            node.kind == Kind::Agent,
            "当前仅支持导出 Agent 节点样例，{} 不是 Agent 节点",
            node.id
        );
        let all_steps = self.steps(run_id)?;
        let step = match attempt {
            Some(n) => all_steps
                .iter()
                .find(|s| s.node == node_id && s.attempt == n)
                .with_context(|| format!("找不到运行 #{run_id} 节点 {node_id} 第 {n} 次尝试"))?,
            None => all_steps
                .iter()
                .rev()
                .find(|s| !s.superseded && s.node == node_id)
                .with_context(|| format!("运行 #{run_id} 的节点 {node_id} 还没有执行记录"))?,
        };
        ensure!(
            !step.before.is_empty(),
            "步骤缺少开始前的产品快照，无法导出可复验样例"
        );
        if out_dir.exists() && fs::read_dir(out_dir)?.next().is_some() {
            bail!("目标目录 {} 非空，请指定新的样例目录", out_dir.display());
        }

        let agent = workflow.agent(&node)?.clone();
        let body = workflow.instructions(&node)?.to_owned();
        let inputs = self.inputs(step.id)?;
        let outputs = self.outputs(step.id)?;
        let mut notices = Vec::new();
        if let Some(cause) = step.cause
            && let Some(failed_step) = all_steps.iter().find(|s| s.id == cause)
            && workflow.node(&failed_step.node).is_ok()
        {
            notices.push(self.sent_back(&workflow, &all_steps, failed_step)?);
        }

        let parent = out_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let stage = tempfile::tempdir_in(parent)?;
        let stage_root = stage.path();
        fs::create_dir_all(stage_root.join("inputs"))?;
        fs::create_dir_all(stage_root.join("baseline"))?;

        export_tree(&self.product(run_id), &step.before, &stage_root.join("product"))?;
        fs::write(stage_root.join("body.md"), &body)?;

        let mut case_inputs = Vec::new();
        for (index, input) in inputs.iter().enumerate() {
            let safe_name = sanitize_filename(&input.name);
            let bytes = fs::read(&input.path)
                .with_context(|| format!("无法读取输入原件 {}", input.path.display()))?;
            let rel = format!("inputs/{index}-{safe_name}.{}", extension(&bytes));
            let actual_fp = fingerprint(&bytes)?;
            ensure!(
                actual_fp == input.fingerprint,
                "输入 {} 原件指纹已变化，拒绝导出损坏样例",
                input.name
            );
            fs::write(stage_root.join(&rel), &bytes)?;
            case_inputs.push(CaseInput {
                name: input.name.clone(),
                from: prompt::source_label(input, &all_steps),
                file: rel,
                fingerprint: input.fingerprint.clone(),
                feedback: input.feedback,
            });
        }

        let mut baseline_outputs = BTreeMap::new();
        for output in &outputs {
            let safe_name = sanitize_filename(&output.name);
            let bytes = fs::read(&output.path)
                .with_context(|| format!("无法读取产出原件 {}", output.path.display()))?;
            let rel = format!("baseline/{safe_name}.{}", extension(&bytes));
            fs::write(stage_root.join(&rel), &bytes)?;
            baseline_outputs.insert(output.name.clone(), rel);
        }

        let commands = node
            .commands
            .iter()
            .filter_map(|name| workflow.commands.get(name).map(|argv| (name.clone(), argv.clone())))
            .collect();

        let case = Case {
            format: CASE_FORMAT,
            name: format!("run-{run_id}-{}-attempt-{}", node.id, step.attempt),
            source: CaseSource {
                run: run_id,
                step: step.id,
                node: node.id.clone(),
                attempt: step.attempt,
                before_tree: step.before.clone(),
            },
            node,
            agent,
            commands,
            env: workflow.env.clone(),
            inputs: case_inputs,
            notices,
            baseline: CaseBaseline {
                status: step.status,
                reason: step.reason.clone(),
                outputs: baseline_outputs,
            },
            expect: Some(CaseExpect {
                passed: Some(step.status == StepStatus::Passed),
            }),
        };
        fs::write(
            stage_root.join("case.json"),
            serde_json::to_string_pretty(&case)?,
        )?;

        if out_dir.exists() {
            fs::remove_dir(out_dir)?;
        }
        fs::rename(stage.keep(), out_dir)?;
        Ok(case)
    }
}

impl Case {
    pub fn load(dir: &Path) -> Result<(Self, String)> {
        let manifest = dir.join("case.json");
        let case: Case = serde_json::from_slice(
            &fs::read(&manifest).with_context(|| format!("无法读取样例 {}", manifest.display()))?,
        )
        .context("case.json 格式有误")?;
        ensure!(case.format == CASE_FORMAT, "不支持的样例格式版本 {}", case.format);
        ensure!(
            dir.join("product").is_dir(),
            "样例缺少 product/ 产品快照目录"
        );
        let body = fs::read_to_string(dir.join("body.md")).context("样例缺少 body.md 角色正文")?;
        for input in &case.inputs {
            let path = dir.join(&input.file);
            let bytes =
                fs::read(&path).with_context(|| format!("样例缺少输入文件 {}", input.file))?;
            let actual = fingerprint(&bytes)?;
            ensure!(
                actual == input.fingerprint,
                "样例输入 {} 已被修改（指纹不匹配）",
                input.name
            );
        }
        Ok((case, body))
    }
}

/// Executes a single node in a disposable sandbox directory copied from `case_dir`.
pub fn run_trial(options: &TrialOptions, report_activity: &dyn Fn(&str)) -> Result<TrialReport> {
    let (case, original_body) = Case::load(&options.case_dir)?;
    let mut changed = Vec::new();
    let body = match &options.body_file {
        Some(path) => {
            changed.push("body");
            fs::read_to_string(path)
                .with_context(|| format!("无法读取替换正文 {}", path.display()))?
        }
        None => original_body,
    };
    let mut agent_cfg = case.agent.clone();
    if let Some(model) = &options.model {
        ensure!(
            model
                .split_once('/')
                .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty()),
            "模型需要写成 提供方/模型"
        );
        agent_cfg.model = model.clone();
        if !model.starts_with("local/") {
            agent_cfg.executor = "auto".into();
        }
        changed.push("model");
    }
    if let Some(effort) = &options.effort {
        agent_cfg.effort = effort.clone();
        changed.push("effort");
    }
    if let Some(tier) = &options.service_tier {
        agent_cfg.service_tier = tier.clone();
        changed.push("service_tier");
    } else if options.model.is_some() {
        agent_cfg.drop_unsupported_tier();
    }
    effort::check(&agent_cfg.executor, &agent_cfg.model, &agent_cfg.effort)?;
    service_tier::check(&agent_cfg.executor, &agent_cfg.model, &agent_cfg.service_tier)?;

    let mut trial_node = case.node.clone();
    // Commands that publish are not suggested to a trial.
    let mut blocked_commands = Vec::new();
    let mut allowed_commands = BTreeMap::new();
    for name in &trial_node.commands {
        if let Some(argv) = case.commands.get(name) {
            if is_side_effect_command(name, argv) {
                blocked_commands.push(name.clone());
            } else {
                allowed_commands.insert(name.clone(), argv.clone());
            }
        }
    }
    trial_node.commands = allowed_commands.keys().cloned().collect();

    let sandbox = tempfile::tempdir()?;
    let sandbox_product = sandbox.path().join("product");
    let sandbox_step = sandbox.path().join("step");
    let sandbox_inputs = sandbox.path().join("inputs");
    fs::create_dir_all(&sandbox_step)?;
    fs::create_dir_all(&sandbox_inputs)?;
    copy_dir_all(&options.case_dir.join("product"), &sandbox_product)?;

    let mut inputs = Vec::new();
    let mut from_labels = BTreeMap::new();
    for (index, item) in case.inputs.iter().enumerate() {
        // The case file's own name keeps the extension that says what it is.
        let kind = Path::new(&item.file)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("md");
        let dest = sandbox_inputs.join(format!("{index}-{}.{kind}", sanitize_filename(&item.name)));
        fs::copy(options.case_dir.join(&item.file), &dest)?;
        let synthetic_id = (index as i64) + 1;
        from_labels.insert(synthetic_id, item.from.clone());
        inputs.push(Input {
            name: item.name.clone(),
            from_step: Some(synthetic_id),
            path: dest,
            feedback: item.feedback,
            fingerprint: item.fingerprint.clone(),
        });
    }

    let workflow = Workflow::for_trial(
        &case.name,
        trial_node.clone(),
        body.clone(),
        agent_cfg.clone(),
        allowed_commands.clone(),
        case.env.clone(),
    );
    let prompt_text = build_trial_prompt(
        &workflow,
        &trial_node,
        &sandbox_product,
        &inputs,
        &from_labels,
        &case.notices,
    )?;
    fs::write(sandbox_step.join("prompt.md"), &prompt_text)?;

    let commands_ref: BTreeMap<&str, Vec<String>> = allowed_commands
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let timeout_minutes = options
        .timeout_minutes
        .or(trial_node.timeout_minutes)
        .unwrap_or(DEFAULT_TRIAL_TIMEOUT_MINUTES);

    let mut agent_report = agent::Report::default();
    let run_result = agent::run(
        &agent::Job {
            emit: &|_, _| Ok(()),
            executor: &agent_cfg.executor,
            model: &agent_cfg.model,
            effort: &agent_cfg.effort,
            service_tier: &agent_cfg.service_tier,
            writes: trial_node.writes,
            schema: agent::schema(&trial_node),
            product: &sandbox_product,
            dir: &sandbox_step,
            system: &prompt::system_for(&trial_node, Some(&agent_cfg), &commands_ref),
            prompt: &prompt_text,
            commands: commands_ref,
            env: &case.env,
            readable: inputs.iter().map(|i| i.path.clone()).collect(),
            isolate_workflows: true,
            allowed_files: trial_node.files.clone(),
            allow_extra_usage: false,
            session: executor::Session::Once,
            limit: Limit {
                cancel: Arc::new(AtomicBool::new(false)),
                timeout: Duration::from_secs(timeout_minutes.saturating_mul(60)),
            },
        },
        &mut agent_report,
        &mut |text| report_activity(&format!("试跑 {} · {text}", trial_node.title)),
    );

    let mut baseline_outputs = BTreeMap::new();
    for (name, rel) in &case.baseline.outputs {
        let path = options.case_dir.join(rel);
        let text = match picture_at(&path) {
            Some(found) => format!("图片 {} · {}", found.mime, path.display()),
            None => fs::read_to_string(&path).unwrap_or_default(),
        };
        baseline_outputs.insert(name.clone(), text);
    }
    let baseline = BaselineSummary {
        passed: case.baseline.status == StepStatus::Passed,
        status: case.baseline.status,
        reason: case.baseline.reason.clone(),
        outputs: baseline_outputs,
    };

    let usage = agent_report.usage_json();
    let trial = match run_result {
        Err(err) => TrialOutcome {
            status: StepStatus::Interrupted,
            passed: false,
            reason: format!("{err:#}"),
            failure_layer: Some(if agent_report.extra_usage {
                "extra_usage"
            } else {
                "runtime"
            }),
            outputs: BTreeMap::new(),
            denied: agent_report.denied,
            usage,
        },
        Ok(()) => match &agent_report.outputs {
            None => TrialOutcome {
                status: StepStatus::Failed,
                passed: false,
                reason: "没有交出产出".into(),
                failure_layer: Some("verdict"),
                outputs: BTreeMap::new(),
                denied: agent_report.denied,
                usage,
            },
            Some(delivered) => {
                let mut outs = BTreeMap::new();
                let mut refused = None;
                for (name, give) in &trial_node.gives {
                    let mut value = delivered
                        .get(name)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if let Give::Items { .. } = give {
                        match delivered.get(name).map(each::delivered) {
                            Some(Ok(listed)) if !listed.is_empty() => value = listed,
                            _ => {
                                refused.get_or_insert(format!("清单 {name} 是空的"));
                            }
                        }
                    }
                    // The sandbox goes away, so a picture is told by what it
                    // is rather than where it was.
                    if let Give::Image { .. } = give {
                        match picture::deliver(&sandbox_product, &value, &sandbox_step, name)
                            .and_then(|file| Ok(fs::read(file)?))
                        {
                            Ok(bytes) => {
                                let print = fingerprint(&bytes)?;
                                value = format!(
                                    "图片 {} · 指纹 {}",
                                    picture::picture(&bytes).map_or("", |p| p.mime),
                                    prompt::short_fingerprint(&print)
                                );
                            }
                            Err(error) => {
                                refused.get_or_insert(format!("产出 {name}：{error:#}"));
                            }
                        }
                    }
                    outs.insert(name.clone(), value);
                }
                let verdict = match refused {
                    Some(reason) => Verdict::failed(reason),
                    None => Verdict::of(&trial_node, |name| {
                        outs.get(name).map(String::as_str).unwrap_or_default()
                    }),
                };
                TrialOutcome {
                    status: if verdict.passed {
                        StepStatus::Passed
                    } else {
                        StepStatus::Failed
                    },
                    passed: verdict.passed,
                    failure_layer: (!verdict.passed).then_some("verdict"),
                    reason: verdict.reason,
                    outputs: outs,
                    denied: agent_report.denied,
                    usage,
                }
            }
        },
    };

    let comparison = TrialComparison {
        same_verdict: baseline.passed == trial.passed && baseline.status == trial.status,
        matches_expect: case
            .expect
            .and_then(|e| e.passed)
            .map(|want| trial.passed == want && trial.status != StepStatus::Interrupted),
    };

    Ok(TrialReport {
        case_name: case.name,
        node: trial_node.id,
        model: agent_cfg.model,
        effort: agent_cfg.effort,
        service_tier: agent_cfg.service_tier,
        notice: agent_report.notice,
        changed,
        blocked_commands,
        baseline,
        trial,
        comparison,
    })
}

fn build_trial_prompt(
    workflow: &Workflow,
    node: &Node,
    product: &Path,
    inputs: &[Input],
    from_labels: &BTreeMap<i64, String>,
    notices: &[String],
) -> Result<String> {
    let mut text = workflow.instructions(node)?.to_owned();
    text.push_str("\n# 输入\n");
    for input in inputs.iter().filter(|i| !i.feedback) {
        let from = input
            .from_step
            .and_then(|id| from_labels.get(&id))
            .map(String::as_str)
            .unwrap_or("run");
        let fp = prompt::short_fingerprint(&input.fingerprint);
        prompt::append_input(&mut text, "input", &input.name, from, fp, &input.path)?;
    }
    if !node.files.is_empty() {
        text.push_str("\n# 产品文件\n");
        for name in &node.files {
            prompt::append_file(&mut text, name, &product.join(name))?;
        }
    }
    if !notices.is_empty() {
        use std::fmt::Write as _;
        let _ = writeln!(text, "\n# 这次为什么重做\n\n{}", notices.join("\n"));
        for input in inputs.iter().filter(|i| i.feedback) {
            let from = input
                .from_step
                .and_then(|id| from_labels.get(&id))
                .map(String::as_str)
                .unwrap_or("run");
            let fp = prompt::short_fingerprint(&input.fingerprint);
            prompt::append_input(&mut text, "feedback", &input.name, from, fp, &input.path)?;
        }
    }
    Ok(text)
}

fn is_side_effect_command(name: &str, argv: &[String]) -> bool {
    let lower_name = name.to_ascii_lowercase();
    if matches!(
        lower_name.as_str(),
        "stage" | "commit" | "push" | "publish" | "deploy" | "release" | "send"
    ) {
        return true;
    }
    let tokens: Vec<String> = argv.iter().map(|s| s.to_ascii_lowercase()).collect();
    if tokens.first().is_some_and(|p| p == "git" || p.ends_with("git.exe")) {
        return tokens
            .iter()
            .skip(1)
            .any(|arg| matches!(arg.as_str(), "add" | "commit" | "push" | "tag" | "reset" | "clean"));
    }
    if tokens
        .first()
        .is_some_and(|p| p == "npm" || p == "npm.cmd" || p == "cargo" || p == "cargo.exe")
    {
        return tokens.iter().skip(1).any(|arg| arg == "publish");
    }
    false
}

fn extension(content: &[u8]) -> &'static str {
    picture::picture(content).map_or("md", |found| found.extension)
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
