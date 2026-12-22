//! Only the CLI owns the run, its lock and the model process tree.
//! Inherited file handles survive the GUI closing, including during preflight.
use crate::sys;
use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
};

pub enum Action {
    Start(PathBuf, String),
    Chat {
        conversation: i64,
        /// Left out, both follow what the conversation or its node has.
        model: Option<String>,
        effort: Option<String>,
        service_tier: Option<String>,
        /// The workflow on the canvas, for a conversation about no node.
        workflow: Option<PathBuf>,
        text: String,
    },
    ApplyRerun(i64),
    Decide {
        run: i64,
        step: i64,
        pass: bool,
        note: String,
        constraints: String,
    },
    Rerun(i64, String),
    Resume(i64, bool),
    Stop(i64),
    TryCase {
        case_dir: PathBuf,
        body_file: Option<PathBuf>,
        model: Option<String>,
        effort: Option<String>,
        service_tier: Option<String>,
    },
}

pub struct Job {
    child: Child,
    output: File,
    errors: File,
}

impl Job {
    pub fn launch(project: &Path, action: Action) -> Result<Self> {
        Self::spawn(sys::command(sys::cli_exe()?), project, action)
    }

    pub fn spawn(mut cmd: std::process::Command, project: &Path, action: Action) -> Result<Self> {
        let cli = PathBuf::from(cmd.get_program());
        cmd.arg("--project")
            .arg(project)
            .args(["--json", "flow"])
            .stdin(Stdio::null());
        let input = |text: String| -> Result<File> {
            let mut file = tempfile::tempfile()?;
            file.write_all(text.as_bytes())?;
            file.rewind()?;
            Ok(file)
        };
        match action {
            Action::Chat {
                conversation,
                model,
                effort,
                service_tier,
                workflow,
                text,
            } => {
                cmd.args(["conversation", "send"])
                    .arg(conversation.to_string());
                if let Some(model) = model {
                    cmd.arg("--model").arg(model);
                }
                if let Some(level) = effort {
                    cmd.arg("--effort").arg(level);
                }
                if let Some(tier) = service_tier {
                    cmd.arg("--service-tier").arg(tier);
                }
                if let Some(dir) = workflow {
                    cmd.arg("--workflow").arg(dir);
                }
                cmd.args(["--message", "-"]).stdin(input(text)?);
            }
            Action::ApplyRerun(message) => {
                cmd.arg("apply").arg(message.to_string()).arg("rerun");
            }
            Action::Start(dir, text) => {
                cmd.arg("start")
                    .arg(dir)
                    .arg("--product")
                    .arg(project)
                    .args(["--requirement", "-"])
                    .stdin(input(text)?);
            }
            Action::Decide {
                run,
                step,
                pass,
                note,
                constraints,
            } => {
                cmd.arg("decide")
                    .arg(run.to_string())
                    .arg(if pass { "pass" } else { "reject" })
                    .arg("--step")
                    .arg(step.to_string())
                    .arg("--note")
                    .arg(note);
                if !constraints.is_empty() {
                    cmd.arg("--constraints").arg(constraints);
                }
            }
            Action::Rerun(run, node) => {
                cmd.arg("rerun").arg(run.to_string()).arg(node);
            }
            Action::Resume(run, more) => {
                cmd.arg("resume").arg(run.to_string());
                if more {
                    cmd.args(["--more", "1"]);
                }
            }
            Action::Stop(run) => {
                cmd.arg("stop").arg(run.to_string());
            }
            Action::TryCase {
                case_dir,
                body_file,
                model,
                effort,
                service_tier,
            } => {
                cmd.arg("try").arg("--case").arg(case_dir);
                if let Some(body) = body_file {
                    cmd.arg("--body").arg(body);
                }
                if let Some(m) = model {
                    cmd.arg("--model").arg(m);
                }
                if let Some(level) = effort {
                    cmd.arg("--effort").arg(level);
                }
                if let Some(tier) = service_tier {
                    cmd.arg("--service-tier").arg(tier);
                }
            }
        }
        let output = tempfile::tempfile()?;
        let errors = tempfile::tempfile()?;
        let child = cmd
            .stdout(output.try_clone()?)
            .stderr(errors.try_clone()?)
            .spawn()
            .with_context(|| format!("启动失败，请检查 {}", cli.display()))?;
        Ok(Self {
            child,
            output,
            errors,
        })
    }

    pub fn finished(&mut self) -> Result<bool> {
        let Some(status) = self.child.try_wait()? else {
            return Ok(false);
        };
        if !matches!(status.code(), Some(0 | 3)) {
            self.output.rewind()?;
            let result: serde_json::Value =
                serde_json::from_reader(&self.output).unwrap_or_default();
            // A requested stop is also a non-zero completion.
            if result["run"]["status"] == "已停止" {
                return Ok(true);
            }
            if let Some(error) = result["error"].as_str() {
                bail!("{error}");
            }
            self.errors.rewind()?;
            let mut log = String::new();
            self.errors.read_to_string(&mut log)?;
            bail!("后台执行中断（{status}）\n{log}");
        }
        Ok(true)
    }

    pub fn take_json(&mut self) -> Result<serde_json::Value> {
        self.output.rewind()?;
        serde_json::from_reader(&self.output).context("后台返回结果不是有效的 JSON")
    }

    pub fn cancel(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            {
                let _ = sys::command("taskkill")
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .output();
            }
            #[cfg(unix)]
            {
                let _ = sys::command("kill")
                    .args(["-9", &self.child.id().to_string()])
                    .output();
            }
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
