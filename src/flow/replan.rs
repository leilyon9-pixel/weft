//! Looking at a run's plan again when a node has failed once more: asking the
//! default agent what to do, checking what it proposes and recording it.

use super::proposal::{self, Built, Current};
use super::store::NewRevision;
use super::*;

const SYSTEM: &str = r#"你在复核一次工作流运行的计划：某一步打回过之后又没有通过。判断按原计划再打回一次是否还有意义。只读取和分析，不要修改任何文件。
verdict 三选一：
- continue：按原计划打回。
- revise：改这次运行的计划。
- help：需要用户提供资源、判断或授权，停下等用户。没有新证据也没有新办法时选它，说明缺什么。
步骤正文或需求写明不能看、不能用或不能做的，改计划时照样遵守：不能删改这条限制，也不能让别的步骤代看、代做再转交结果。需要突破它才能继续时选 help，写明是哪条限制、为什么需要突破。
reason 写理由；evidence 写所依据的产出引用（节点.产出，逗号分隔，至少一个，只能用下面列出的）；expected 写接下来预期观察到什么变化。
verdict 为 revise 时，change 填一个 JSON 字符串 {"workflow": 改后的完整 workflow.json, "bodies": {新增和改了正文的节点 ID: 完整 Markdown}}；否则填空字符串。
改法规则（违反会被拒绝）：
- 需要更多证据时，在原打回目标之前新增节点：原打回目标的 reads 增加新节点的产出，失败节点的 on_fail.goto 改指新节点（或更早的步骤），让原有的修复、检查、验收全部重跑。
- 新节点只能是 agent 或 command，不带 on_fail 和 end（原有节点的 end 不能增删改），不能读失败节点及其下游的产出（会成环）；要让它看到失败现场，把对应产出加进失败节点的 on_fail.send。
- 新节点只能用失败节点和它上游已经用到的命令。命令节点退出码非零会让运行停下，只在命令能成功退出时用它。
- 不能删节点或改 ID，不能改工作流级的字段。
- 原有步骤的执行顺序不能变（按 reads 排序，同时就绪的按书写顺序）；新节点在 nodes 里写在读取它的节点之前。
- 人工节点不能改。命令节点以及带 pass、end 或 on_fail 的节点只能改 on_fail.goto 和 on_fail.send（send 只增不减）。
- 其他 agent 节点只能增加 reads、改正文，且只限原打回目标和它之后的步骤。
- 打回目标只能是原目标或它的上游，它要读的产出现在必须都已存在。
完成后交付全部字段（有 deliver 工具就调用它）。"#;

fn schema() -> Value {
    let text = |about: &str| json!({"type":"string","description":about});
    json!({
        "type": "object",
        "properties": {
            "verdict": {"type":"string","enum":["continue","revise","help"]},
            "reason": text("理由"),
            "evidence": text("依据的产出引用，逗号分隔"),
            "expected": text("预期观察到的变化"),
            "change": text("改计划时的 {workflow, bodies} JSON，否则为空"),
        },
        "required": ["verdict", "reason", "evidence", "expected", "change"],
        "additionalProperties": false,
    })
}

/// How a version the AI made has done: by the first conclusive attempt of the
/// failed node since the review.
pub(super) fn outcome(revision: &Revision, steps: &[Step]) -> Option<Outcome> {
    if revision.source != Author::Ai || revision.version.is_none() || revision.withdrawn {
        return None;
    }
    let failed = steps.iter().find(|s| Some(s.id) == revision.step)?;
    let retest = steps
        .iter()
        .filter(|s| !s.superseded && s.id > failed.id && s.node == failed.node)
        .find_map(|s| match s.status {
            StepStatus::Passed => Some(Outcome::Passed),
            StepStatus::Failed => Some(Outcome::Failed),
            _ => None,
        });
    Some(retest.unwrap_or(Outcome::Pending))
}

/// The nodes of `after` that `before` lacks (true) or defines differently
/// (false).
pub fn changed_nodes(before: &WorkflowView, after: &WorkflowView) -> BTreeMap<String, bool> {
    after
        .workflow
        .nodes
        .iter()
        .filter_map(|node| match before.workflow.node(&node.id) {
            Err(_) => Some((node.id.clone(), true)),
            Ok(old) => (json!(old) != json!(node)
                || before.bodies.get(&node.id) != after.bodies.get(&node.id))
            .then(|| (node.id.clone(), false)),
        })
        .collect()
}

/// What a review concluded, after every check.
struct Answer {
    verdict: Conclusion,
    reason: String,
    evidence: Value,
    expected: String,
    plan: Option<Built>,
}

impl Flow {
    /// Reviews the plan before going back from the failed step `id`. Returns
    /// why the run has to wait, if it has to.
    pub(super) fn review(
        &self,
        session: &Session,
        id: i64,
        report: &dyn Fn(&str),
    ) -> Result<Option<Wait>> {
        let run = &session.run;
        let steps = self.steps(run.id)?;
        let failed = steps
            .iter()
            .find(|s| s.id == id)
            .context("找不到没有通过的步骤")?;
        let node = session.workflow.node(&failed.node)?;
        let index_file = session.dir.join("index");
        let code = Code {
            dir: &session.product,
            index: &index_file,
            base: &run.base,
        };
        self.end_cut_off_review(run, &code, id)?;
        let events = self.events(id, 0)?;
        // Each start has refs of its own, which keep its objects.
        let count = events.iter().filter(|e| e.kind == "review_start").count() + 1;
        let start = format!("run-{}/review-{id}-{count}", run.id);
        let tree = code.snapshot(&start)?;
        record_git_state(&session.product, &start)?;
        let (head, index) = git_state(&session.product, &format!("refs/weft/{start}"))?;
        let kept = State { tree, head, index };
        self.store.event(
            id,
            "review_start",
            json!({"tree": kept.tree, "head": kept.head, "index": kept.index}),
        )?;
        self.store.set_activity(id, "复核计划")?;
        report(&format!("{} · 复核计划", node.title));

        let dir = self.step_dir(run.id, id).join("review");
        fs::create_dir_all(&dir)?;
        let mut spent = agent::Report::default();
        let answer = self.consult(session, failed, &dir, &mut spent, report);
        self.put_back(run, &code, id, &kept)?;
        self.store.set_activity(id, "")?;

        let wait = match &answer {
            Ok(a) => (a.verdict == Conclusion::Help).then_some(Wait::Help),
            Err(_) if spent.extra_usage => Some(Wait::ExtraUsage),
            Err(_) => Some(Wait::Interrupted),
        };
        let answer = answer.unwrap_or_else(|error| Answer {
            verdict: Conclusion::Cut,
            reason: format!("{error:#}"),
            evidence: json!([]),
            expected: String::new(),
            plan: None,
        });
        let plan = answer.plan.as_ref();
        let version = self.store.conclude(&NewRevision {
            run: run.id,
            source: Author::Ai,
            step: Some(id),
            verdict: answer.verdict,
            reason: &answer.reason,
            evidence: answer.evidence,
            expected: &answer.expected,
            changes: json!(plan.map(|p| p.changes.clone()).unwrap_or_default()),
            diff: plan.map_or("", |p| &p.diff),
            plan: plan.map(|p| &p.after),
            usage: spent.usage_json(),
        })?;
        let version = version.map_or_else(String::new, |v| format!(" · 计划 v{v}"));
        report(&format!(
            "{} · 复核 {}{version} {}",
            node.title,
            answer.verdict.as_str(),
            answer.reason
        ));
        Ok(wait)
    }

    /// A review whose process died never put the copy back. Does that for the
    /// failed `step`, if it has one, and records the review as over.
    pub(super) fn end_cut_off_review(&self, run: &Run, code: &Code, step: i64) -> Result<()> {
        let events = self.events(step, 0)?;
        let Some(cut_off) = events
            .iter()
            .rfind(|e| matches!(e.kind.as_str(), "review_start" | "review_end"))
            .filter(|e| e.kind == "review_start")
        else {
            return Ok(());
        };
        let text = |key: &str| {
            let value = cut_off.payload[key].as_str();
            value.map(str::to_owned).context("复核开始时的状态没有记全")
        };
        let started = State {
            tree: text("tree")?,
            head: text("head")?,
            index: text("index")?,
        };
        self.put_back(run, code, step, &started)?;
        self.store.event(
            step,
            "review_end",
            json!({"verdict": Conclusion::Cut, "reason": "执行进程已退出"}),
        )
    }

    /// Returns the product copy to `kept`. What it held instead stays under
    /// refs named by its content, and is recorded with the failed step.
    fn put_back(&self, run: &Run, code: &Code, step: i64, kept: &State) -> Result<()> {
        let dir = code.dir;
        let tree = code.snapshot(&format!("run-{}/review", run.id))?;
        let head = git(dir, &["rev-parse", "HEAD"])?;
        let index = git(dir, &["write-tree"])?;
        let branch = format!("refs/heads/{}", run.branch);
        if tree == kept.tree
            && head == kept.head
            && index == kept.index
            && git(dir, &["symbolic-ref", "-q", "HEAD"]).is_ok_and(|head| head == branch)
        {
            return Ok(());
        }
        let found = format!(
            "refs/weft/run-{}/review-{step}-found-{}-{}-{}",
            run.id,
            short_fingerprint(&tree),
            short_fingerprint(&head),
            short_fingerprint(&index)
        );
        git(dir, &["update-ref", &found, &tree])?;
        git(dir, &["update-ref", &format!("{found}-head"), &head])?;
        git(dir, &["update-ref", &format!("{found}-index"), &index])?;
        let files = code.changed(&kept.tree, &tree)?;
        let held = State { tree, head, index };
        code.restore_state(&run.branch, kept, &held)?;
        self.store.event(
            step,
            "review_reverted",
            json!({"files": files, "ref": found}),
        )
    }

    /// Asks the model, giving it one chance to put a refused answer right. An
    /// error means the review was cut short.
    fn consult(
        &self,
        session: &Session,
        failed: &Step,
        dir: &Path,
        spent: &mut agent::Report,
        report: &dyn Fn(&str),
    ) -> Result<Answer> {
        let setup = session
            .workflow
            .default_agent()
            .context("没有默认 agent")?;
        let node = session.workflow.node(&failed.node)?;
        let materials = self.materials(session, failed.item.as_ref())?;
        let prompt = self.review_prompt(session, failed, &materials)?;
        let mut refused: Option<(String, Value)> = None;
        loop {
            let mut text = prompt.clone();
            if let Some((why, answer)) = &refused {
                text.push_str(&format!(
                    "\n# 上一次的回答没有通过校验\n\n{why}\n\n上一次的回答：{answer}\n改正后重新给出完整回答。\n"
                ));
            }
            fs::write(dir.join("prompt.md"), &text)?;
            spent.outputs = None;
            agent::run(
                &agent::Job {
                    emit: &|kind, payload| self.store.event(failed.id, kind, payload),
                    executor: &setup.executor,
                    model: &setup.model,
                    effort: &setup.effort,
                    service_tier: &setup.service_tier,
                    writes: false,
                    schema: schema(),
                    product: &session.product,
                    dir,
                    system: SYSTEM,
                    prompt: &text,
                    commands: BTreeMap::new(),
                    env: &session.env()?,
                    readable: materials.iter().map(|i| i.path.clone()).collect(),
                    isolate_workflows: false,
                    allowed_files: Vec::new(),
                    allow_extra_usage: session.run.allow_extra_usage,
                    session: crate::runtime::executor::Session::Once,
                    limit: session.limit(node),
                },
                spent,
                &mut |text| report(&format!("{} · 复核 · {text}", node.title)),
            )?;
            let answer = Value::Object(spent.outputs.clone().unwrap_or_default());
            match self.judge(session, failed, &answer) {
                Ok(answer) => return Ok(answer),
                Err(error) if refused.is_none() => refused = Some((format!("{error:#}"), answer)),
                Err(error) => {
                    return Ok(Answer {
                        verdict: Conclusion::Rejected,
                        reason: format!("回答没有通过校验，按原计划继续：{error:#}"),
                        evidence: json!([]),
                        expected: String::new(),
                        plan: None,
                    });
                }
            }
        }
    }

    /// Every named output the run has by now, as a step of `item` would see it.
    fn materials(&self, session: &Session, item: Option<&Item>) -> Result<Vec<Input>> {
        let mut found = Vec::new();
        for name in session.workflow.available_outputs(None) {
            found.extend(self.input(session, &name, item)?);
        }
        Ok(found)
    }

    fn review_prompt(
        &self,
        session: &Session,
        failed: &Step,
        materials: &[Input],
    ) -> Result<String> {
        let workflow = &session.workflow;
        let steps = self.active_steps(session.run.id)?;
        let node = workflow.node(&failed.node)?;
        let back = node.on_fail.as_ref().context("没有打回目标")?;
        let (used, allowed) = loops(node, &steps).context("没有打回目标")?;
        let view = workflow.view();
        let mut text = format!(
            "# 这次失败\n\n“{}”（{}）第 {} 次没有通过：{}\n打回目标是“{}”（{}），按原上限还能打回 {} 次。\n",
            node.title,
            node.id,
            failed.attempt,
            failed.reason,
            workflow.node(&back.goto)?.title,
            back.goto,
            allowed.saturating_sub(used),
        );
        text.push_str(&format!(
            "\n# 当前计划\n\n{}\n\n# 步骤记录\n\n",
            serde_json::to_string_pretty(
                &json!({"workflow": view.workflow, "bodies": view.bodies})
            )?
        ));
        for step in &steps {
            text.push_str(&format!(
                "- {}#{} {} {} {}\n",
                step.node,
                step.attempt,
                step.trigger.as_str(),
                step.status.as_str(),
                step.reason
            ));
        }
        text.push_str("\n# 此前的复核\n\n");
        for past in self.revisions(session.run.id)? {
            if past.source == Author::Ai && !past.withdrawn {
                text.push_str(&format!(
                    "- {}：{}；预期：{}\n",
                    past.verdict.as_str(),
                    past.reason,
                    past.expected
                ));
            }
        }
        text.push_str("\n# 可以引用的产出\n");
        let all = self.steps(session.run.id)?;
        for input in materials {
            prompt::append_input(
                &mut text,
                "output",
                &input.name,
                &source_label(input, &all),
                short_fingerprint(&input.fingerprint),
                &input.path,
            )?;
        }
        Ok(text)
    }

    /// Checks an answer against what the run really has.
    fn judge(&self, session: &Session, failed: &Step, answer: &Value) -> Result<Answer> {
        let text = |key: &str| answer[key].as_str().unwrap_or_default().trim().to_owned();
        let verdict = match text("verdict").as_str() {
            "continue" => Conclusion::Keep,
            "revise" => Conclusion::Revise,
            "help" => Conclusion::Help,
            _ => bail!("没有给出结论 verdict（continue、revise 或 help）"),
        };
        let (reason, expected) = (text("reason"), text("expected"));
        ensure!(!reason.is_empty(), "缺少理由 reason");
        ensure!(!expected.is_empty(), "缺少预期 expected");
        let mut evidence = Vec::new();
        for name in text("evidence")
            .split([',', '，', '、', ' ', '\n'])
            .filter(|name| !name.is_empty())
        {
            let input = self
                .input(session, name, failed.item.as_ref())?
                .with_context(|| format!("依据引用的产出 {name} 不存在"))?;
            evidence.push(json!({"name": name, "path": input.path}));
        }
        ensure!(!evidence.is_empty(), "缺少依据 evidence");
        let plan = (verdict == Conclusion::Revise)
            .then(|| -> Result<Built> {
                let change: Value = serde_json::from_str(&text("change"))
                    .context("change 应是 {workflow, bodies} 的 JSON")?;
                // The run's own copy, so shared roles stay as they were frozen.
                let current = Current {
                    dir: session.dir.join("workflow"),
                    workflow: session.workflow.clone(),
                };
                let built = proposal::build(
                    &session.product,
                    Some(&current),
                    &json!({"workflow": change["workflow"], "bodies": change["bodies"]}),
                )?;
                self.check_revision(session, failed, &built.after)?;
                Ok(built)
            })
            .transpose()?;
        Ok(Answer {
            verdict,
            reason,
            evidence: json!(evidence),
            expected,
            plan,
        })
    }

    /// What a run may change about its own plan, on top of being a definition
    /// that could be saved.
    fn check_revision(&self, session: &Session, step: &Step, new: &Workflow) -> Result<()> {
        let old = &session.workflow;
        let settings = |w: &Workflow| {
            let mut value = json!(w);
            value.as_object_mut().map(|o| o.remove("nodes"));
            value
        };
        ensure!(
            settings(old) == settings(new),
            "只能改节点和正文，不能改工作流的 name、env、commands、requires、agent 和 replan"
        );
        let failed = old.node(&step.node)?;
        let target = &failed.on_fail.as_ref().context("没有打回目标")?.goto;
        for node in &old.nodes {
            let title = &node.title;
            let now = new
                .node(&node.id)
                .map_err(|_| anyhow::anyhow!("不能删除步骤「{title}」或改它的 ID"))?;
            let body_kept = old.bodies.get(&node.id) == new.bodies.get(&node.id);
            let mut allowed = node.clone();
            if node.kind == Kind::Human {
                ensure!(
                    json!(node) == json!(now) && body_kept,
                    "「{title}」是人工节点，不能改"
                );
            } else if node.kind == Kind::Command
                || !node.pass.is_empty()
                || node.end.is_some()
                || node.on_fail.is_some()
            {
                if let (Some(a), Some(b)) = (&mut allowed.on_fail, &now.on_fail) {
                    ensure!(
                        a.send.iter().all(|s| b.send.contains(s)),
                        "「{title}」打回时带回的内容只能增加"
                    );
                    a.goto.clone_from(&b.goto);
                    a.send.clone_from(&b.send);
                }
                ensure!(
                    json!(allowed) == json!(now) && body_kept,
                    "「{title}」是检查步骤，只能改打回到哪里和带回什么"
                );
            } else {
                ensure!(
                    node.reads.iter().all(|r| now.reads.contains(r)),
                    "「{title}」原有的读取不能减少"
                );
                allowed.reads.clone_from(&now.reads);
                ensure!(
                    json!(allowed) == json!(now),
                    "「{title}」只能增加读取和改正文"
                );
                ensure!(
                    (body_kept && node.reads == now.reads)
                        || old.upstream(node).contains(target.as_str()),
                    "「{title}」在原打回目标之前，不能改"
                );
            }
        }
        let used: BTreeSet<&String> = old
            .upstream(failed)
            .into_iter()
            .filter_map(|id| old.node(id).ok())
            .flat_map(|n| n.run.iter().chain(&n.commands))
            .collect();
        let before_target = new.upstream(new.node(target)?);
        for node in new.nodes.iter().filter(|n| old.node(&n.id).is_err()) {
            let title = &node.title;
            ensure!(node.kind != Kind::Human, "新步骤只能是 AI 或命令步骤");
            ensure!(node.on_fail.is_none(), "新步骤「{title}」不能带 on_fail");
            ensure!(node.end.is_none(), "新步骤「{title}」不能带 end");
            ensure!(node.each.is_none(), "新步骤「{title}」不能带 each");
            ensure!(
                !node.gives.values().any(|g| matches!(g, Give::Items { .. })),
                "新步骤「{title}」不能交出清单"
            );
            ensure!(
                before_target.contains(node.id.as_str()),
                "新步骤「{title}」必须在原打回目标之前：让原打回目标（或它上游的步骤）读取它的产出"
            );
            for name in node.run.iter().chain(&node.commands) {
                ensure!(
                    used.contains(name),
                    "新步骤「{title}」不能用命令 {name}：失败步骤和它上游没有用过"
                );
            }
            for file in &node.files {
                ensure!(
                    session.product.join(file).is_file(),
                    "新步骤「{title}」引用的文件 {file} 不存在"
                );
            }
        }
        // A new source from outside a loop would start its list over.
        for end in new.nodes.iter().filter(|n| n.each.is_some()) {
            let was = old.loop_sources(old.node(&end.id)?);
            if let Some(more) = new.loop_sources(end).into_iter().find(|id| !was.contains(id)) {
                bail!(
                    "不能让逐项循环依赖循环外的新来源（{more}），那会让清单从头来；只能改打回目标、带回的内容，或在循环里加步骤"
                );
            }
        }
        // Steps that only the written order puts after a check must stay
        // there, so compare the order they run in.
        let kept = new.order().into_iter().filter(|n| old.node(&n.id).is_ok());
        if let Some((was, now)) = old.order().into_iter().zip(kept).find(|(a, b)| a.id != b.id) {
            bail!(
                "原有步骤的执行顺序不能变：原来轮到「{}」的地方变成了「{}」",
                was.title,
                now.title
            );
        }
        for node in &old.nodes {
            let (Some(was), Some(now)) =(&node.on_fail, &new.node(&node.id)?.on_fail) else {
                continue;
            };
            let moved = was.goto != now.goto;
            if moved {
                ensure!(
                    new.upstream(new.node(&was.goto)?).contains(now.goto.as_str()),
                    "「{}」的打回目标只能是原目标或它的上游",
                    node.title
                );
            }
            if moved || node.id == failed.id {
                let goto = new.node(&now.goto)?;
                for name in &goto.reads {
                    ensure!(
                        self.input(session, name, step.item.as_ref())?.is_some(),
                        "打回到「{}」时它要读的 {name} 还没有产出",
                        goto.title
                    );
                }
            }
        }
        Ok(())
    }
}
