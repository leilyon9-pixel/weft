//! How far a step has got: the list the model keeps of what it owes, and the
//! files the step has made or changed. Reading either leaves the working copy
//! and both of its indexes as they are.

use super::definition::Node;
use super::{DEFAULT_TIMEOUT_MINUTES, Flow, Step};
use crate::sys::{command, git_output};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The event that replaces a step's whole list.
pub(crate) const TASKS: &str = "tasks";
/// Ignored directories that hold what tools fetch or build, not what a step
/// makes.
const DEPENDENCIES: &[&str] = &[
    ".git",
    ".gradle",
    ".venv",
    "__pycache__",
    "build",
    "dist",
    "node_modules",
    "target",
    "venv",
];
/// As many ignored files as are looked at, so a cache cannot stall a read.
const IGNORED_LIMIT: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Done,
    Doing,
    Todo,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Task {
    pub text: String,
    pub status: TaskStatus,
}

/// The payload of a [`TASKS`] event.
pub(crate) fn tasks_event(tasks: &[Task]) -> Value {
    json!({ "items": tasks })
}

pub fn listed_tasks(payload: &Value) -> Vec<Task> {
    Vec::<Task>::deserialize(&payload["items"]).unwrap_or_default()
}

/// What the list says is being done now.
pub(crate) fn current_task(payload: &Value) -> Option<String> {
    listed_tasks(payload)
        .into_iter()
        .find(|task| task.status == TaskStatus::Doing)
        .map(|task| task.text)
}

#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    pub attempt: i64,
    pub started: String,
    /// Seconds since 1970, to count on from while the step runs.
    #[serde(skip)]
    pub since: u64,
    pub elapsed_seconds: u64,
    /// The time each of the node's runs or commands may take.
    pub limit_minutes: u64,
    pub tasks: Vec<Task>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StepFile {
    /// Relative to the product copy, with forward slashes.
    pub path: String,
    /// Added by the step rather than changed.
    pub new: bool,
    #[serde(skip)]
    pub modified: Option<SystemTime>,
}

/// Files by the directory they are in, the top one named "".
pub fn by_directory(files: &[StepFile]) -> Vec<(&str, Vec<&StepFile>)> {
    let mut grouped: BTreeMap<&str, Vec<&StepFile>> = BTreeMap::new();
    for file in files {
        let directory = file.path.rsplit_once('/').map_or("", |(dir, _)| dir);
        grouped.entry(directory).or_default().push(file);
    }
    grouped.into_iter().collect()
}

/// What it takes to list a step's files, apart from the database, so that it
/// can be done on another thread.
#[derive(Clone, Debug, PartialEq)]
pub struct FileScan {
    pub product: PathBuf,
    index: PathBuf,
    before: String,
    /// The tree the step left, if it has ended.
    after: String,
    started: f64,
    finished: Option<f64>,
}

impl FileScan {
    pub fn running(&self) -> bool {
        self.finished.is_none()
    }

    /// The files added or changed since the step started. An ignored file is
    /// not in any snapshot, so it counts if it was written while the step ran.
    pub fn run(&self) -> Result<Vec<StepFile>> {
        // Weft's own index holds the files as of its last snapshot, with what
        // git needs to tell unchanged ones at a glance. A copy of it is used.
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        fs::copy(&self.index, &index).context("读不到这一步开始时的快照")?;
        let git = |args: &[&str]| -> Result<Vec<String>> {
            let mut cmd = command("git");
            cmd.current_dir(&self.product)
                .env("GIT_INDEX_FILE", &index)
                .args(["--no-optional-locks", "-c", "core.quotepath=false"])
                .args(args);
            Ok(String::from_utf8_lossy(&git_output(&mut cmd)?)
                .split_terminator('\0')
                .map(str::to_owned)
                .collect())
        };
        let mut found = BTreeMap::new();
        let mut diff = vec!["diff", "--name-status", "--no-renames", "-z", &self.before];
        let ended = self.finished.is_some() && !self.after.is_empty();
        if ended {
            diff.push(&self.after);
        }
        for pair in git(&diff)?.chunks(2) {
            if let [status, path] = pair
                && status != "D"
            {
                found.insert(path.clone(), status == "A");
            }
        }
        if !ended {
            for path in git(&["ls-files", "-z", "--others", "--exclude-standard"])? {
                found.insert(path, true);
            }
        }
        let ignored = git(&[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])?;
        let mut left = IGNORED_LIMIT;
        for path in ignored {
            self.ignored(path.trim_end_matches('/'), &mut left, &mut found);
        }
        Ok(found
            .into_iter()
            .map(|(path, new)| StepFile {
                modified: fs::metadata(self.product.join(&path))
                    .and_then(|m| m.modified())
                    .ok(),
                path,
                new,
            })
            .collect())
    }

    /// Takes in the ignored files at `path` that date from the step's time.
    fn ignored(&self, path: &str, left: &mut usize, found: &mut BTreeMap<String, bool>) {
        if *left == 0 || path.split('/').any(|part| DEPENDENCIES.contains(&part)) {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(self.product.join(path)) else {
            return;
        };
        if meta.is_dir() {
            let Ok(entries) = fs::read_dir(self.product.join(path)) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                self.ignored(&format!("{path}/{}", name.to_string_lossy()), left, found);
            }
        } else if meta.is_file() {
            *left -= 1;
            let at = |seconds: f64| UNIX_EPOCH + Duration::from_secs_f64(seconds);
            let within = |time: std::io::Result<SystemTime>| {
                time.is_ok_and(|time| {
                    time >= at(self.started)
                        && self.finished.is_none_or(|end| time <= at(end))
                })
            };
            let new = within(meta.created());
            if new || within(meta.modified()) {
                found.insert(path.to_owned(), new);
            }
        }
    }
}

impl Flow {
    /// The times and task list of a step, `node` being its definition if the
    /// run's plan still has it.
    pub fn progress(&self, step: &Step, node: Option<&Node>) -> Result<Progress> {
        let (since, end) = self.store.step_times(step.id)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0., |d| d.as_secs_f64());
        Ok(Progress {
            attempt: step.attempt,
            started: step.started.clone(),
            since: since as u64,
            elapsed_seconds: (end.unwrap_or(now) - since).max(0.) as u64,
            limit_minutes: node
                .and_then(|n| n.timeout_minutes)
                .unwrap_or(DEFAULT_TIMEOUT_MINUTES),
            tasks: self
                .store
                .last_event(step.id, TASKS)?
                .map_or_else(Vec::new, |payload| listed_tasks(&payload)),
        })
    }

    pub fn file_scan(&self, run: i64, step: &Step) -> Result<FileScan> {
        let (started, finished) = self.store.step_times(step.id)?;
        Ok(FileScan {
            product: self.product(run),
            index: self.run_dir(run).join("index"),
            before: step.before.clone(),
            after: step.after.clone(),
            started,
            finished,
        })
    }
}

/// Such as `第 2 次 · 开始 … · 已用 3 分 5 秒 / 限时 60 分钟`.
pub fn progress_line(progress: &Progress, elapsed_seconds: u64) -> String {
    let (minutes, seconds) = (elapsed_seconds / 60, elapsed_seconds % 60);
    let spent = match minutes {
        0 => format!("{seconds} 秒"),
        _ => format!("{minutes} 分 {seconds} 秒"),
    };
    format!(
        "第 {} 次 · 开始 {} · 已用 {spent} / 限时 {} 分钟",
        progress.attempt,
        progress.started.get(11..).unwrap_or(&progress.started),
        progress.limit_minutes
    )
}

/// The path of a step's file on disk.
pub fn step_path(product: &Path, file: &StepFile) -> PathBuf {
    file.path.split('/').fold(product.to_owned(), |path, part| path.join(part))
}
