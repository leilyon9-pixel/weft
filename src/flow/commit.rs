//! Committing by hand what a stopped run has changed. Such a commit stays on the
//! run's branch only until the run goes on: it is then taken back, so that the
//! run finds its copy as it left it.

use super::*;

const COMMITTED: &str = "committed";

impl Flow {
    /// Commits everything changed in a run's copy to its branch and returns the
    /// commit, or nothing if there is nothing to commit.
    pub fn commit(&self, id: i64, message: Option<&str>) -> Result<Option<String>> {
        // Said before waiting for the lock, which the run itself would hold.
        self.idle(id)?;
        let _lock = self.store.lock_run(id)?;
        let run = self.idle(id)?;
        self.mend(&run)?;
        let last = self.active_steps(id)?.pop().context("运行没有记录")?;
        let product = self.product(id);
        let index_file = self.run_dir(id).join("index");
        let code = Code {
            dir: &product,
            index: &index_file,
            base: &run.base,
        };
        self.end_cut_off_review(&run, &code, last.id)?;
        code.on_branch(&run.branch)?;

        let head = git(&product, &["rev-parse", "HEAD"])?;
        let index = git(&product, &["write-tree"])?;
        let message = message.map_or_else(|| format!("Weft 运行 #{id} 的改动"), str::to_owned);
        let committed = (|| {
            git(&product, &["add", "-A"])?;
            if git(&product, &["write-tree"])? == git(&product, &["rev-parse", "HEAD^{tree}"])? {
                return Ok(None);
            }
            git(&product, &["commit", "--quiet", "-m", &message])?;
            git(&product, &["rev-parse", "HEAD"]).map(Some)
        })();
        let Ok(Some(commit)) = &committed else {
            git(&product, &["read-tree", &index])?;
            return committed.context("提交失败");
        };
        // The record needs these to outlive the branch moving back.
        let name = format!("refs/weft/run-{id}/commit-{}", short_fingerprint(commit));
        git(&product, &["update-ref", &name, commit])?;
        git(&product, &["update-ref", &format!("{name}-index"), &index])?;
        self.store.event(
            last.id,
            COMMITTED,
            json!({"commit": commit, "head": head, "index": index}),
        )?;
        committed
    }

    pub(super) fn idle(&self, id: i64) -> Result<Run> {
        let run = self.run(id)?;
        ensure!(run.status != RunStatus::Running, "运行 #{id} 正在执行");
        Ok(run)
    }

    /// What the copy's head and staging area were before the commits made by
    /// hand that it is still at. Both are returned as given if it is at none,
    /// and what was staged since such a commit stays.
    pub(super) fn before_commit(
        &self,
        run: &Run,
        mut head: String,
        mut index: String,
    ) -> Result<(String, String)> {
        let mut made = Vec::new();
        for step in self.steps(run.id)? {
            made.extend(
                self.events(step.id, 0)?
                    .into_iter()
                    .filter(|e| e.kind == COMMITTED)
                    .map(|e| e.payload),
            );
        }
        let product = self.product(run.id);
        while let Some(record) = made.iter().rfind(|r| r["commit"] == head.as_str()) {
            let tree = git(&product, &["rev-parse", &format!("{head}^{{tree}}")])?;
            let field = |key: &str| {
                let value = record[key].as_str().map(str::to_owned);
                value.context("提交记录不全")
            };
            if index == tree {
                index = field("index")?;
            }
            head = field("head")?;
        }
        Ok((head, index))
    }

    /// Takes the commits made by hand off the branch, leaving the files alone.
    pub(super) fn take_back_commit(&self, run: &Run) -> Result<()> {
        let product = self.product(run.id);
        let head = git(&product, &["rev-parse", "HEAD"])?;
        let index = git(&product, &["write-tree"])?;
        let (old_head, old_index) = self.before_commit(run, head.clone(), index)?;
        if old_head != head {
            git(&product, &["update-ref", "HEAD", &old_head])?;
            git(&product, &["read-tree", &old_index])?;
        }
        Ok(())
    }
}
