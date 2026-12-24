//! What a step has finished so far. It lies on disk from the moment it is
//! written, so when the step is cut off the execution that takes it up finds it.

use super::{
    Flow, Step,
    progress::{TASKS, Task, TaskStatus, listed_tasks},
};
use anyhow::{Context, Result};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

/// Tells commands, and the scripts an agent runs, where that is.
pub(super) const PARTIAL_ENV: &str = "WEFT_PARTIAL_DIR";
/// How previews name the directory, which a run gives in full.
pub(super) const PARTIAL_PREVIEW: &str = "<本步目录>/partial";
/// How many of the kept files a prompt names.
const NAMED_FILES: usize = 100;

impl Flow {
    /// `step` and the cut-off steps it takes up, the newest first.
    fn executions(&self, step: i64) -> Result<Vec<i64>> {
        let mut chain = vec![step];
        while let Some(earlier) = self.store.continued(chain[chain.len() - 1])? {
            chain.push(earlier);
        }
        Ok(chain)
    }

    /// The directory `step` keeps its finished parts in: the one of the first
    /// execution, however often it was cut off since.
    pub(super) fn partial_dir(&self, run: i64, step: i64) -> Result<PathBuf> {
        let first = *self.executions(step)?.last().context("没有执行记录")?;
        Ok(self.step_dir(run, first).join("partial"))
    }

    /// Tells the next execution how far the `cut` one got.
    pub(super) fn left_off(&self, run: i64, cut: &Step) -> Result<String> {
        let mut text = format!(
            "上一次执行没有做完（{}）。当前目录可能有未完成的改动，检查后在其上继续，已经做完的部分不要重做。",
            cut.reason
        );
        // An execution may have been cut off before it made a list of its own.
        for step in self.executions(cut.id)? {
            let tasks = self
                .store
                .last_event(step, TASKS)?
                .map_or_else(Vec::new, |payload| listed_tasks(&payload));
            if tasks.is_empty() {
                continue;
            }
            text.push_str("\n\n中断时的任务清单：\n");
            for Task { text: task, status } in tasks {
                let mark = match status {
                    TaskStatus::Done => "已完成",
                    TaskStatus::Doing => "进行中",
                    TaskStatus::Todo => "未开始",
                };
                let _ = writeln!(text, "- [{mark}] {task}");
            }
            break;
        }
        let dir = self.partial_dir(run, cut.id)?;
        let files = files_in(&dir)?;
        if !files.is_empty() {
            let _ = write!(
                text,
                "\n\n已做完的部分存在 {}，先读再接着做：\n",
                dir.display()
            );
            for file in files.iter().take(NAMED_FILES) {
                let _ = writeln!(text, "- {file}");
            }
            if files.len() > NAMED_FILES {
                let _ = writeln!(text, "- 等共 {} 个文件", files.len());
            }
        }
        Ok(text.trim_end().to_owned())
    }
}

/// The files under `dir`, relative to it and in order.
fn files_in(dir: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_owned()];
    while let Some(next) = open.pop() {
        if !next.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&next)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                open.push(entry.path());
            } else {
                let path = entry.path();
                let name = path.strip_prefix(dir)?.to_string_lossy();
                found.push(name.replace('\\', "/"));
            }
        }
    }
    found.sort();
    Ok(found)
}
