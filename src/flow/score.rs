//! Scores a command hands over, and going back to the round that did best.
//! Rounds are compared only since the node last passed, and inside a loop over
//! a list only among those of one item.

use super::*;

/// The number a command wrote.
pub(super) fn read(file: &Path) -> Result<f64> {
    ensure!(file.is_file(), "没有写出数值文件：{}", file.display());
    let text = fs::read_to_string(file)
        .with_context(|| format!("无法读取数值 {}", file.display()))?;
    text.trim()
        .parse()
        .ok()
        .filter(|value: &f64| value.is_finite())
        .with_context(|| format!("不是有限的数字：{}", file.display()))
}

/// A round that failed with a score.
struct Round<'a> {
    step: &'a Step,
    /// Its place among all the run's steps, which names its snapshots.
    number: usize,
    score: f64,
}

/// What a node's scores are called.
fn label<'a>(node: &'a Node, keep: &'a KeepBest) -> &'a str {
    match node.gives.get(&keep.by).map(Give::about) {
        Some(about) if !about.is_empty() => about,
        _ => &keep.by,
    }
}

fn worse(better: Better, score: f64, than: f64) -> bool {
    match better {
        Better::Higher => score < than,
        Better::Lower => score > than,
    }
}

fn keep_best_of(node: &Node) -> Option<&KeepBest> {
    node.on_fail.as_ref()?.keep_best.as_ref()
}

impl Flow {
    fn score(&self, step: i64, name: &str) -> Result<Option<f64>> {
        let found = self.outputs(step)?.into_iter().find(|o| o.name == name);
        Ok(found.and_then(|o| read(&o.path).ok()))
    }

    /// The rounds of the node of `upto` that count against it, oldest first:
    /// those since it last passed, up to `upto`, that failed with a score.
    fn rounds<'a>(&self, steps: &'a [Step], by: &str, upto: &Step) -> Result<Vec<Round<'a>>> {
        let mut rounds = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            if step.node != upto.node
                || step.item != upto.item
                || step.id > upto.id
                || step.superseded && !upto.superseded
            {
                continue;
            }
            match step.status {
                StepStatus::Passed => rounds.clear(),
                StepStatus::Failed => {
                    if let Some(score) = self.score(step.id, by)? {
                        rounds.push(Round {
                            step,
                            number: index + 1,
                            score,
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(rounds)
    }

    /// Puts the code back to how the best round found it, if the failed `step`,
    /// which left the files as `tree`, did worse. Returns what was done.
    pub(super) fn keep_best(
        &self,
        session: &Session,
        node: &Node,
        step: i64,
        code: &Code,
        tree: &str,
    ) -> Result<Option<String>> {
        let Some(keep) = keep_best_of(node) else {
            return Ok(None);
        };
        let Some(score) = self.score(step, &keep.by)? else {
            return Ok(None);
        };
        let run = &session.run;
        let steps = self.steps(run.id)?;
        let current = steps.iter().find(|s| s.id == step).context("找不到这一步")?;
        // The step is still running, so it is not among its own rounds. Of
        // equally good ones the latest counts.
        let best = self
            .rounds(&steps, &keep.by, current)?
            .into_iter()
            .reduce(|best, next| {
                if worse(keep.better, next.score, best.score) {
                    best
                } else {
                    next
                }
            });
        let Some(best) = best.filter(|best| worse(keep.better, score, best.score)) else {
            return Ok(None);
        };
        code.on_branch(&run.branch)?;
        let checkpoint = format!("refs/weft/run-{}/{}-before", run.id, best.number);
        ensure!(
            git(code.dir, &["rev-parse", "--verify", &checkpoint])? == best.step.before,
            "节点开始快照不匹配"
        );
        let (head, index) = git_state(code.dir, &checkpoint)?;
        let found = State {
            tree: tree.to_owned(),
            head: git(code.dir, &["rev-parse", "HEAD"])?,
            index: git(code.dir, &["write-tree"])?,
        };
        let back = State {
            tree: best.step.before.clone(),
            head,
            index,
        };
        self.restore_noting(step, code, &run.branch, &back, &found, &found)?;
        let attempt = best.step.attempt;
        self.store
            .event(step, "restored", json!({"attempt": attempt}))?;
        Ok(Some(format!(
            "{} {score}，差于第 {attempt} 次的 {}，代码已还原到第 {attempt} 次开始前",
            label(node, keep),
            best.score
        )))
    }

    /// What a node done over is told: what failed and what became of the
    /// changes made so far.
    pub(super) fn sent_back(
        &self,
        workflow: &Workflow,
        steps: &[Step],
        cause: &Step,
    ) -> Result<String> {
        let failed = workflow.node(&cause.node)?;
        let mut text = format!("“{}”没有通过：{}。", failed.title, cause.reason);
        let mut restored = None;
        if let Some(keep) = keep_best_of(failed) {
            let scores: Vec<_> = self
                .rounds(steps, &keep.by, cause)?
                .iter()
                .map(|r| format!("第 {} 次 {}", r.step.attempt, r.score))
                .collect();
            if !scores.is_empty() {
                let way = match keep.better {
                    Better::Higher => "高",
                    Better::Lower => "低",
                };
                text.push_str(&format!(
                    "上次通过之后历轮{}（越{way}越好）：{}。",
                    label(failed, keep),
                    scores.join("、")
                ));
            }
            restored = self
                .events(cause.id, 0)?
                .iter()
                .find(|e| e.kind == "restored")
                .and_then(|e| e.payload["attempt"].as_i64());
        }
        match restored {
            Some(attempt) => text.push_str(&format!(
                "第 {} 次的改动已撤掉，当前目录是第 {attempt} 次“{}”开始前的代码；下面的材料来自被撤掉的第 {} 次。",
                cause.attempt, failed.title, cause.attempt
            )),
            None => text.push_str("当前目录保留着已有的改动，在其上修正。"),
        }
        Ok(text)
    }
}
