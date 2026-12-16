//! Product code as a run sees it: snapshots, restoring one, and the changes a
//! run has made. Snapshots are bare trees under `refs/pinode/`, so the branch
//! to be delivered keeps only the commits the workflow makes.

use crate::project::{command, git_output};
use anyhow::{Context, Result};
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
        self.run(&["update-ref", &format!("refs/pinode/{name}"), &tree])?;
        Ok(tree)
    }

    /// Puts the files back to `tree`. The last snapshot must be current.
    pub fn restore(&self, tree: &str) -> Result<()> {
        self.run(&["read-tree", "--reset", "-u", tree])?;
        Ok(())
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
