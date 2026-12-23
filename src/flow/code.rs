//! Product code as a run sees it: snapshots, restoring one, and the changes a
//! run has made. Snapshots are bare trees under `refs/weft/`, so the branch
//! to be delivered keeps only the commits the workflow makes.

use crate::sys::{command, git, git_output};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// A run's working copy, with an index of its own so that taking a snapshot
/// never disturbs what the workflow itself has staged.
pub struct Code<'a> {
    pub dir: &'a Path,
    pub index: &'a Path,
    pub base: &'a str,
}

/// The files, the staging area and the branch's commit as they were at one
/// moment.
pub struct State {
    pub tree: String,
    pub head: String,
    pub index: String,
}

impl Code<'_> {
    fn git(&self, args: &[&str]) -> Command {
        let mut cmd = command("git");
        cmd.current_dir(self.dir)
            .env("GIT_INDEX_FILE", self.index)
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let output = git_output(&mut self.git(args))?;
        Ok(String::from_utf8_lossy(&output).trim_end().to_owned())
    }

    /// Stores the files as they are now and returns the tree.
    pub fn snapshot(&self, name: &str) -> Result<String> {
        if !self.index.exists() {
            // Keeps files that are tracked despite being ignored.
            self.run(&["read-tree", self.base])?;
        }
        self.run(&["add", "-A"])?;
        let tree = self.run(&["write-tree"])?;
        self.run(&["update-ref", &format!("refs/weft/{name}"), &tree])?;
        Ok(tree)
    }

    /// Puts the files back to `tree`. The last snapshot must be current.
    pub fn restore(&self, tree: &str) -> Result<()> {
        self.run(&["read-tree", "--reset", "-u", tree])?;
        Ok(())
    }

    /// Fails unless the run's branch is the one checked out.
    pub fn on_branch(&self, branch: &str) -> Result<()> {
        ensure!(
            git(self.dir, &["symbolic-ref", "HEAD"])? == format!("refs/heads/{branch}"),
            "运行副本分支已改变"
        );
        Ok(())
    }

    /// Checks out `branch` at the commit, staging area and files of `state`.
    /// The last snapshot must be current.
    pub fn restore_state(&self, branch: &str, state: &State) -> Result<()> {
        let branch = format!("refs/heads/{branch}");
        git(self.dir, &["symbolic-ref", "HEAD", &branch])?;
        git(self.dir, &["update-ref", &branch, &state.head])?;
        git(self.dir, &["read-tree", &state.index])?;
        self.restore(&state.tree)
    }

    /// The paths that differ between two trees.
    pub fn changed(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let names = self.run(&[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-renames",
            "--name-only",
            from,
            to,
        ])?;
        Ok(names.lines().map(str::to_owned).collect())
    }

    /// Writes everything changed since the run began, as of `tree`.
    pub fn changes(&self, tree: &str, file: &Path) -> Result<()> {
        let mut cmd = self.git(&["-c", "core.quotepath=false", "diff", "--no-ext-diff"]);
        cmd.args(["--no-color", self.base, tree])
            .stdout(File::create(file)?);
        git_output(&mut cmd)?;
        Ok(())
    }
}

/// Exports a stored Git tree into a clean standalone directory without touching
/// the repository's worktree or index.
pub fn export_tree(repo: &Path, tree: &str, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let index = tempfile::NamedTempFile::new()?;
    let index_path = index.into_temp_path();
    let _ = std::fs::remove_file(&index_path);
    let mut read = command("git");
    read.current_dir(repo)
        .env("GIT_INDEX_FILE", &*index_path)
        .args(["read-tree", tree]);
    git_output(&mut read)?;
    let prefix = format!(
        "{}{}",
        std::path::absolute(dest)?.display(),
        std::path::MAIN_SEPARATOR
    );
    let mut checkout = command("git");
    checkout
        .current_dir(repo)
        .env("GIT_INDEX_FILE", &*index_path)
        .args(["checkout-index", "-a", "-f", &format!("--prefix={prefix}")]);
    git_output(&mut checkout)?;
    Ok(())
}

/// Identifies content, so a later run can tell whether an input changed.
pub fn fingerprint(content: &[u8]) -> Result<String> {
    let mut child = command("git")
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("无法启动 Git")?;
    child
        .stdin
        .take()
        .context("无法写入 Git")?
        .write_all(content)?;
    let output = child.wait_with_output()?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
