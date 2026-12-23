//! Changing by hand what a stopped run goes by: the body of a node of its plan,
//! or its requirement. Only this run changes, and nothing is executed; `rerun`
//! or `resume` takes it from there.

use super::*;
use serde::Serialize;
use store::NewRevision;

/// What a change needs before the run goes by it.
#[derive(Serialize)]
pub struct Revised {
    pub run: i64,
    /// The version of the plan a changed body made.
    pub version: Option<i64>,
    /// The node to rerun, if a step has already gone by what was changed.
    pub rerun: Option<String>,
    /// Whether `resume` gets the change used.
    pub resume: bool,
    /// Items of a list that are done went by the old text and are not redone.
    pub items_kept: bool,
}

/// The file holding the requirement a run goes by now. A change writes the next
/// one and leaves those that steps have read as they are.
pub(super) fn requirement_file(dir: &Path) -> PathBuf {
    numbered(dir, latest_number(dir))
}

fn numbered(dir: &Path, number: u32) -> PathBuf {
    match number {
        1 => dir.join("requirement.md"),
        _ => dir.join(format!("requirement-{number}.md")),
    }
}

fn latest_number(dir: &Path) -> u32 {
    let mut number = 1;
    while numbered(dir, number + 1).exists() {
        number += 1;
    }
    number
}

impl Flow {
    /// Gives a node of this run's plan a new body, as a new version of the plan.
    pub fn set_body(&self, id: i64, node: &str, body: &str) -> Result<Revised> {
        self.idle(id)?;
        let _lock = self.store.lock_run(id)?;
        let run = self.idle(id)?;
        let old = self.workflow(id)?;
        let found = old.node(node)?;
        ensure!(
            found.kind != Kind::Command,
            "节点 {node} 是命令节点，正文不影响执行"
        );
        ensure!(!body.trim().is_empty(), "节点提示词正文不能为空");
        ensure!(old.instructions(found)? != body, "正文没有变化");
        let mut new = old.clone();
        new.edit_node(node, Some(body.to_owned()), None, None)?;
        new.validate()?;

        let steps = self.active_steps(id)?;
        let at = self.current_item(&old, node, &steps)?;
        let ran = |s: &&Step| s.node == node;
        let latest = steps
            .iter()
            .rfind(|s| ran(s) && (at.is_none() || s.item == at));
        let version = self.store.add_revision(
            &NewRevision {
                run: id,
                source: Author::User,
                step: steps.iter().rfind(ran).map(|s| s.id),
                verdict: Conclusion::Revise,
                reason: &format!("手动修改「{}」的正文", found.title),
                evidence: json!([]),
                expected: "",
                changes: json!(proposal::changes(Some(&old), &new, &BTreeMap::new())),
                diff: &proposal::full_diff(Some(&old), &new)?,
                plan: Some(&new),
                usage: json!({}),
            },
            self.plan_version(id)?,
        )?;
        let cut_off = steps
            .last()
            .is_some_and(|s| s.node == node && s.status == StepStatus::Interrupted);
        Ok(Revised {
            run: id,
            version,
            rerun: latest.map(|s| s.node.clone()),
            resume: resumes(&run) && (latest.is_none() || cut_off),
            items_kept: at.is_some() && steps.iter().any(|s| ran(&s) && s.item != at),
        })
    }

    /// Replaces the requirement of this run.
    pub fn set_requirement(&self, id: i64, text: &str) -> Result<Revised> {
        self.idle(id)?;
        let _lock = self.store.lock_run(id)?;
        let run = self.idle(id)?;
        let summary = requirement_summary(text)?;
        let dir = self.run_dir(id);
        ensure!(
            fs::read_to_string(requirement_file(&dir))? != text,
            "需求没有变化"
        );

        // The first step, among the latest of each node that reads it: going
        // back there redoes all the others.
        let workflow = self.workflow(id)?;
        let steps = self.active_steps(id)?;
        let mut first: Option<&Step> = None;
        let mut items_kept = false;
        for node in &workflow.nodes {
            if !node.reads.iter().any(|r| r == REQUIREMENT) {
                continue;
            }
            let at = self.current_item(&workflow, &node.id, &steps)?;
            let ran = |s: &&Step| s.node == node.id;
            items_kept |= at.is_some() && steps.iter().any(|s| ran(&s) && s.item != at);
            let latest = steps
                .iter()
                .rfind(|s| ran(s) && (at.is_none() || s.item == at));
            first = first.into_iter().chain(latest).min_by_key(|s| s.id);
        }

        // Whole or not there at all: a file with this name is the requirement.
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        staged.write_all(text.as_bytes())?;
        staged.persist(numbered(&dir, latest_number(&dir) + 1))?;
        self.store.set_requirement(id, summary)?;
        Ok(Revised {
            run: id,
            version: None,
            rerun: first.map(|s| s.node.clone()),
            resume: resumes(&run) && first.is_none(),
            items_kept,
        })
    }
}

/// Whether `resume` would take the run on.
fn resumes(run: &Run) -> bool {
    matches!(run.status, RunStatus::Waiting | RunStatus::Stopped) && run.wait != Some(Wait::Confirm)
}
