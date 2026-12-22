//! Desktop single-node isolated trial & comparison workbench.
//!
//! Exports frozen step snapshots to `<data_dir>/cases/` (or `<project>/cases/`),
//! runs `weft-cli flow try` asynchronously, and displays side-by-side baseline
//! vs trial verdicts and outputs with one-click apply-back to role or node drafts.

use super::*;
use anyhow::Context;
use egui::{Align, RichText, Ui};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use weft::effort;
use weft::flow::{
    Case,
    background::{Action, Job},
};

pub(super) struct TrialEntry {
    pub path: PathBuf,
    pub label: String,
    pub shared: bool,
}

pub(super) struct TrialPanel {
    pub open: bool,
    pub cases: Vec<TrialEntry>,
    pub selected_case: Option<PathBuf>,
    pub loaded: Option<(Case, String)>,
    pub body_draft: String,
    pub model_draft: String,
    pub effort_draft: String,
    pub running: Option<(Job, Option<tempfile::NamedTempFile>)>,
    pub report: Option<Value>,
    pub error: Option<String>,
}

impl Default for TrialPanel {
    fn default() -> Self {
        Self {
            open: false,
            cases: Vec::new(),
            selected_case: None,
            loaded: None,
            body_draft: String::new(),
            model_draft: String::new(),
            effort_draft: String::new(),
            running: None,
            report: None,
            error: None,
        }
    }
}

pub(super) fn default_cases_dir() -> Result<PathBuf> {
    Ok(sys::data_dir()?.join("cases"))
}

pub(super) fn discover_cases(project: Option<&Path>) -> Vec<TrialEntry> {
    let mut found = Vec::new();
    let mut scan = |root: PathBuf, shared: bool| {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("case.json").is_file())
            .collect();
        dirs.sort();
        dirs.reverse();
        for dir in dirs {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let label = if let Ok((case, _)) = Case::load(&dir) {
                format!("{} · {} (#{} a{})", case.name, case.node.title, case.source.run, case.source.attempt)
            } else {
                name
            };
            found.push(TrialEntry {
                path: dir,
                label,
                shared,
            });
        }
    };
    if let Ok(local) = default_cases_dir() {
        scan(local, false);
    }
    if let Some(proj) = project {
        scan(proj.join("cases"), true);
    }
    found
}

impl App {
    pub(super) fn open_trial_panel(&mut self, select: Option<PathBuf>) {
        self.trial.cases = discover_cases(self.project.as_deref());
        self.trial.open = true;
        if let Some(dir) = select {
            self.select_trial_case(dir);
        } else if self.trial.selected_case.is_none()
            && let Some(first) = self.trial.cases.first()
        {
            self.select_trial_case(first.path.clone());
        }
    }

    pub(super) fn export_and_open_trial(
        &mut self,
        run_id: i64,
        node_id: &str,
        attempt: i64,
        into_project: bool,
    ) -> Result<()> {
        let db = self.db.as_ref().context("运行库不可用")?;
        let base = if into_project {
            self.project
                .as_deref()
                .context("请先打开工程")?
                .join("cases")
        } else {
            default_cases_dir()?
        };
        fs::create_dir_all(&base)?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dir = base.join(format!("run-{run_id}-{node_id}-a{attempt}-{ts}"));
        db.export_case(run_id, node_id, Some(attempt), &dir)?;
        self.status = format!("已导出固定快照样例 → {}", dir.display());
        self.open_trial_panel(Some(dir));
        Ok(())
    }

    fn select_trial_case(&mut self, dir: PathBuf) {
        self.trial.selected_case = Some(dir.clone());
        self.trial.report = None;
        self.trial.error = None;
        match Case::load(&dir) {
            Ok((case, body)) => {
                self.trial.body_draft = body.clone();
                self.trial.model_draft = case.agent.model.clone();
                self.trial.effort_draft = case.agent.effort.clone();
                self.trial.loaded = Some((case, body));
            }
            Err(err) => {
                self.trial.loaded = None;
                self.trial.error = Some(format!("{err:#}"));
            }
        }
    }

    pub(super) fn poll_trial(&mut self, ctx: &egui::Context) {
        let Some((job, _temp)) = self.trial.running.as_mut() else {
            return;
        };
        match job.finished() {
            Ok(false) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
            Ok(true) => {
                let (mut job, _temp) = self.trial.running.take().unwrap();
                match job.take_json() {
                    Ok(report) => {
                        self.trial.report = Some(report);
                        self.trial.error = None;
                        self.status = "单节点独立试跑已完成 · 原运行与分支均未改动".into();
                    }
                    Err(e) => {
                        self.trial.error = Some(format!("{e:#}"));
                    }
                }
                ctx.request_repaint();
            }
            Err(e) => {
                self.trial.running = None;
                self.trial.error = Some(format!("{e:#}"));
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn trial_window(&mut self, ctx: &egui::Context) {
        if !self.trial.open {
            return;
        }
        let t = theme(ctx);
        let mut open = self.trial.open;
        let mut pick_case: Option<PathBuf> = None;
        let mut refresh = false;
        let mut start_trial = false;
        let mut cancel_trial = false;
        let mut reset_draft = false;
        let mut apply_to_role: Option<(String, String)> = None;
        let mut apply_to_node: Option<(String, String, String, String)> = None;

        egui::Window::new("单节点固定快照试跑对比台")
            .open(&mut open)
            .collapsible(false)
            .default_size([780., 600.])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let selected_label = self
                        .trial
                        .selected_case
                        .as_ref()
                        .and_then(|p| self.trial.cases.iter().find(|c| &c.path == p))
                        .map(|c| {
                            if c.shared {
                                format!("[工程] {}", c.label)
                            } else {
                                c.label.clone()
                            }
                        })
                        .unwrap_or_else(|| "选择已导出的快照样例…".into());
                    egui::ComboBox::from_id_salt("trial_case_picker")
                        .selected_text(selected_label)
                        .width((ui.available_width() - 90.).max(220.))
                        .show_ui(ui, |ui| {
                            for entry in &self.trial.cases {
                                let label = if entry.shared {
                                    format!("[工程] {}", entry.label)
                                } else {
                                    entry.label.clone()
                                };
                                let active = self.trial.selected_case.as_ref() == Some(&entry.path);
                                if ui.selectable_label(active, label).clicked() {
                                    pick_case = Some(entry.path.clone());
                                }
                            }
                        });
                    if button(ui, "刷新样例", ButtonKind::Ghost).clicked() {
                        refresh = true;
                    }
                });

                if self.trial.cases.is_empty() {
                    ui.add_space(12.);
                    ui.weak("还没有已导出的快照样例。打开任意运行记录并选中已执行的 Agent 节点，点击「导出样例并试跑」即可一键生成。");
                    return;
                }

                let Some((case, original_body)) = self.trial.loaded.clone() else {
                    if let Some(err) = &self.trial.error {
                        ui.colored_label(t.fail, err);
                    }
                    return;
                };

                ui.add_space(4.);
                ui.weak(format!(
                    "来源：运行 #{} · 节点 {} · 第 {} 次尝试 · 输入 {} 份 · 基准：{} · 隔离临时目录执行",
                    case.source.run,
                    case.node.id,
                    case.source.attempt,
                    case.inputs.len(),
                    case.baseline.status.as_str()
                ));
                ui.separator();

                let body_changed = self.trial.body_draft != original_body;
                let model_changed = self.trial.model_draft != case.agent.model;
                let effort_changed = self.trial.effort_draft != case.agent.effort;
                // The same choice of client as the trial itself makes.
                let executor = if model_changed && !self.trial.model_draft.starts_with("local/") {
                    "auto"
                } else {
                    case.agent.executor.as_str()
                };
                let busy = self.trial.running.is_some();

                ui.columns(2, |cols| {
                    cols[0].label(title(t, "对比变量 ①：节点提示词正文", 12.));
                    cols[0].add_enabled_ui(!busy, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("trial_body_scroll")
                            .max_height(155.)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.trial.body_draft)
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(7),
                                );
                            });
                    });

                    cols[1].label(title(t, "对比变量 ②：订阅模型（可跨模型横向对比）", 12.));
                    cols[1].add_enabled_ui(!busy, |ui| {
                        self.model_lists.editor(
                            ui,
                            executor,
                            &mut self.trial.model_draft,
                            &mut self.trial.effort_draft,
                        );
                    });
                    cols[1].add_space(6.);
                    cols[1].weak(format!(
                        "原运行模型：{} · 强度 {}",
                        case.agent.model,
                        effort::label(&case.agent.effort)
                    ));
                    let mut changed_tags = Vec::new();
                    if body_changed {
                        changed_tags.push("已改提示词");
                    }
                    if model_changed {
                        changed_tags.push("已换模型");
                    }
                    if effort_changed {
                        changed_tags.push("已改强度");
                    }
                    if changed_tags.is_empty() {
                        cols[1].weak("当前变量：与基准一致（可先复现基线）");
                    } else {
                        cols[1].colored_label(t.accent, format!("本次变更：{}", changed_tags.join(" + ")));
                    }
                    cols[1].add_space(8.);
                    cols[1].horizontal_wrapped(|ui| {
                        if busy {
                            ui.spinner();
                            ui.label("正在隔离目录试跑…");
                            if button(ui, "取消试跑", ButtonKind::Secondary).clicked() {
                                cancel_trial = true;
                            }
                        } else {
                            if button(ui, "开始单节点试跑", ButtonKind::Primary).clicked() {
                                start_trial = true;
                            }
                            if (body_changed || model_changed || effort_changed)
                                && button(ui, "恢复基准变量", ButtonKind::Ghost).clicked()
                            {
                                reset_draft = true;
                            }
                        }
                    });
                });

                if let Some(err) = &self.trial.error {
                    ui.add_space(4.);
                    ui.colored_label(t.fail, err);
                }

                if let Some(report) = &self.trial.report {
                    ui.add_space(6.);
                    ui.separator();
                    let base_pass = report["baseline"]["passed"] == true;
                    let trial_pass = report["trial"]["passed"] == true;
                    let same = report["comparison"]["same_verdict"] == true;
                    let layer = report["trial"]["failure_layer"].as_str().unwrap_or("—");
                    ui.horizontal_wrapped(|ui| {
                        ui.label(title(t, "对比结果", 13.));
                        let base_txt = if base_pass { "基准：通过" } else { "基准：不通过" };
                        let trial_txt = if trial_pass { "试跑：通过" } else { "试跑：不通过" };
                        ui.colored_label(if base_pass { t.ok } else { t.fail }, base_txt);
                        ui.label("→");
                        ui.colored_label(if trial_pass { t.ok } else { t.fail }, trial_txt);
                        ui.weak(if same { "判决一致" } else { "判决变化" });
                        if layer != "—" {
                            ui.weak(format!("故障分层：{layer}"));
                        }
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if let Some(role_spec) = &case.node.role
                                && let Some((role_id, _)) = role_spec.split_once('@')
                                && body_changed
                                && button(ui, "带入共享节点发新版", ButtonKind::Primary).clicked()
                            {
                                apply_to_role =
                                    Some((role_id.to_owned(), self.trial.body_draft.clone()));
                            } else if (body_changed || model_changed || effort_changed)
                                && button(ui, "带入当前工作流草稿", ButtonKind::Secondary).clicked()
                            {
                                apply_to_node = Some((
                                    case.node.id.clone(),
                                    self.trial.body_draft.clone(),
                                    self.trial.model_draft.clone(),
                                    self.trial.effort_draft.clone(),
                                ));
                            }
                        });
                    });

                    if let Some(reason) = report["trial"]["reason"].as_str().filter(|s| !s.is_empty()) {
                        ui.colored_label(t.fail, format!("试跑说明：{reason}"));
                    }
                    if let Some(notice) = report["notice"].as_str() {
                        ui.weak(notice);
                    }

                    ui.add_space(4.);
                    egui::ScrollArea::vertical()
                        .id_salt("trial_compare_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            render_output_diff(ui, t, &report["baseline"]["outputs"], &report["trial"]["outputs"]);
                        });
                }
            });

        self.trial.open = open;
        if refresh {
            self.trial.cases = discover_cases(self.project.as_deref());
        }
        if let Some(dir) = pick_case {
            self.select_trial_case(dir);
        }
        if reset_draft
            && let Some((case, orig)) = &self.trial.loaded
        {
            self.trial.body_draft = orig.clone();
            self.trial.model_draft = case.agent.model.clone();
            self.trial.effort_draft = case.agent.effort.clone();
        }
        if cancel_trial
            && let Some((mut job, _temp)) = self.trial.running.take()
        {
            job.cancel();
            self.status = "已取消单节点试跑".into();
        }
        if start_trial {
            let res = (|| -> Result<()> {
                let project = self.project.as_deref().context("请先打开工程")?;
                let case_dir = self
                    .trial
                    .selected_case
                    .clone()
                    .context("请先选择一个快照样例")?;
                let (case, orig_body) = self.trial.loaded.as_ref().context("样例未加载")?;
                let mut temp_file = None;
                let body_file = if self.trial.body_draft != *orig_body {
                    let mut f = tempfile::NamedTempFile::new()?;
                    std::io::Write::write_all(&mut f, self.trial.body_draft.as_bytes())?;
                    let path = f.path().to_path_buf();
                    temp_file = Some(f);
                    Some(path)
                } else {
                    None
                };
                let model = (self.trial.model_draft != case.agent.model)
                    .then(|| self.trial.model_draft.clone());
                let effort = (self.trial.effort_draft != case.agent.effort)
                    .then(|| self.trial.effort_draft.clone());
                let job = Job::launch(
                    project,
                    Action::TryCase {
                        case_dir,
                        body_file,
                        model,
                        effort,
                        service_tier: None,
                    },
                )?;
                self.trial.report = None;
                self.trial.error = None;
                self.trial.running = Some((job, temp_file));
                self.status = "正在隔离临时目录执行单节点试跑…".into();
                Ok(())
            })();
            if let Err(e) = res {
                self.trial.error = Some(format!("{e:#}"));
            }
        }
        if let Some((role_id, new_body)) = apply_to_role {
            if let Ok(()) = self.open_role_editor(&role_id)
                && let Some(draft) = self.editors.role_draft.as_mut()
            {
                draft.body = new_body;
                self.trial.open = false;
                self.status = format!("已将试跑正文带入共享节点 {role_id}，可检查后发布新版本");
            }
        } else if let Some((node_id, new_body, new_model, new_effort)) = apply_to_node
            && let Some(dir) = self.work.dir.clone()
        {
            let r = self
                .load_workflow(dir.clone(), None)
                .and_then(|_| self.choose_node(&node_id, false));
            if r.is_ok() {
                self.layout.show(panel::PanelTab::Workflow);
                self.page = panel::Detail::Definition;
                self.trial.open = false;
                if let Some(view) = &self.work.view
                    && let Ok(node) = view.workflow.node(&node_id)
                {
                    let orig_body = view.bodies.get(&node_id).cloned().unwrap_or_default();
                    let (orig_model, orig_effort) = view
                        .workflow
                        .agent(node)
                        .map(|a| (a.model.clone(), a.effort.clone()))
                        .unwrap_or_default();
                    self.work.edits.insert(
                        (dir, node_id.clone()),
                        inspector::Draft::from_trial(
                            node.title.clone(),
                            orig_body,
                            new_body,
                            orig_model,
                            new_model,
                            orig_effort,
                            new_effort,
                            node.writes,
                        ),
                    );
                    self.status = format!("已将试跑改动带入节点 {node_id} 草稿，请核对后保存");
                }
            } else {
                self.report(r);
            }
        }
    }
}

fn render_output_diff(ui: &mut Ui, t: &Theme, base: &Value, trial: &Value) {
    let mut keys = std::collections::BTreeSet::new();
    if let Some(map) = base.as_object() {
        keys.extend(map.keys().cloned());
    }
    if let Some(map) = trial.as_object() {
        keys.extend(map.keys().cloned());
    }
    if keys.is_empty() {
        ui.weak("无产出字段可对比");
        return;
    }
    for key in keys {
        let left = base[&key].as_str().unwrap_or("（无）");
        let right = trial[&key].as_str().unwrap_or("（无）");
        let same = left == right;
        ui.horizontal(|ui| {
            ui.label(title(t, format!("产出 · {key}"), 12.));
            ui.colored_label(
                if same { t.fg2 } else { t.accent },
                if same { "内容一致" } else { "有差异" },
            );
        });
        ui.columns(2, |cols| {
            cols[0].label(RichText::new("基准输出").size(11.).color(t.fg2));
            prose_block(&mut cols[0], ("base", &key), left);
            cols[1].label(RichText::new("本次试跑输出").size(11.).color(t.fg2));
            prose_block(&mut cols[1], ("trial", &key), right);
        });
        ui.add_space(6.);
    }
}
