//! The run on the canvas: what it is doing above the graph, how its plan
//! changed, and its earlier versions, which can only be read.

use super::*;
use super::gallery;
use anyhow::Context;
use egui::{Sense, Ui};
use weft::flow::{self, Author, Revision};

/// Each line under the canvas toolbar.
pub(super) const FACT_ROW: f32 = 20.;

/// What is said above the graph of a run.
pub(super) struct Facts {
    /// Number of the plan in effect, once it is not the first.
    version: Option<i64>,
    /// The earlier version on show, and the one in effect.
    old: Option<(i64, i64)>,
    /// The step at hand and how the run stands.
    now: String,
    goal: String,
    /// Why the plan is as it is.
    change: Option<String>,
    /// How that has done, or what will tell.
    proof: Option<String>,
}

impl Facts {
    /// The lines below the toolbar.
    pub(super) fn rows(&self) -> usize {
        1 + usize::from(self.change.is_some())
    }
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// One line, cut where it runs out of room; hovering shows all of it.
fn fact(ui: &mut Ui, text: impl Into<String>, color: egui::Color32) {
    ui.add(egui::Label::new(RichText::new(text).size(12.).color(color)).truncate());
}

impl App {
    pub(super) fn facts(&self) -> Option<Facts> {
        if self.work.preview.is_some() {
            return None;
        }
        let run = self.work.active()?;
        let view = self.work.view.as_ref()?;
        let plan = self.work.plan;
        let old = self.work.shown.map(|shown| (shown, plan));
        let step = self.work.latest();
        let state = step
            .filter(|s| s.activity == "复核计划")
            .map_or_else(
                || run_state(run),
                |s| &s.activity,
            );
        let now = step
            .and_then(|s| view.workflow.node(&s.node).ok())
            .map_or_else(|| state.into(), |n| format!("{} · {state}", n.title));
        let now = match step.and_then(|s| s.item.as_ref()) {
            Some(item) => format!("{now} · {}", item.label()),
            None => now,
        };
        // Only the return edges that have been used.
        let mut left = Vec::new();
        let mut edges = 0;
        for node in view.workflow.order() {
            if let Some((used, max)) = flow::loops(node, &self.work.steps) {
                edges += 1;
                if used > 0 {
                    left.push((&node.title, max.saturating_sub(used)));
                }
            }
        }
        let mut goal = format!("目标  {}", first_line(&run.requirement));
        if old.is_none() && !left.is_empty() {
            let left: Vec<_> = left
                .iter()
                .map(|(title, left)| match edges {
                    1 => left.to_string(),
                    _ => format!("{title} {left}"),
                })
                .collect();
            goal = format!("打回剩 {}  ·  {goal}", left.join(" · "));
        }
        let review = reviewed(&self.work, plan).filter(|_| old.is_none());
        let change = review.map(|r| {
            if r.version.is_some() {
                format!("本次变化 {}", first_line(&r.reason))
            } else {
                format!("复核 {} · {}", r.verdict.as_str(), first_line(&r.reason))
            }
        });
        let proof = review.and_then(|r| {
            let outcome = r.outcome?;
            Some(format!("{}：{}", outcome.as_str(), first_line(&r.expected)))
        });
        Some(Facts {
            version: (plan > 1).then_some(plan),
            old,
            now,
            goal,
            change,
            proof,
        })
    }

    /// The part of the facts that shares the toolbar's line.
    pub(super) fn fact_lead(&mut self, ui: &mut Ui, facts: &Facts) {
        let t = theme(ui.ctx());
        if let Some((shown, current)) = facts.old {
            if button(ui, "回到当前", ButtonKind::Primary).clicked() {
                let result = self.show_version(None);
                self.report(result);
            }
            fact(
                ui,
                format!("查看旧版本 v{shown}（当前 v{current}）· 只读"),
                t.strong,
            );
            return;
        }
        if let Some(version) = facts.version
            && button(ui, &format!("计划 v{version}"), ButtonKind::Secondary).clicked()
        {
            self.open_changes();
        }
        ui.add(egui::Label::new(title(t, &facts.now, 12.)).truncate());
    }

    /// The lines below the toolbar.
    pub(super) fn fact_lines(&mut self, ui: &mut Ui, facts: &Facts, area: Rect) {
        let t = theme(ui.ctx());
        let row = |i: usize| {
            Rect::from_min_size(
                area.min + vec2(10., i as f32 * FACT_ROW),
                vec2(area.width() - 20., FACT_ROW),
            )
        };
        let mut open = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(row(0)), |ui| {
            ui.horizontal_centered(|ui| fact(ui, &facts.goal, t.fg));
        });
        if let Some(change) = &facts.change {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row(1)), |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    open = ui
                        .add(
                            egui::Label::new(RichText::new("查看变化").size(12.).color(t.accent))
                                .sense(Sense::click()),
                        )
                        .clicked();
                    // Kept apart, so that a long reason does not push the
                    // proof out of sight.
                    if let Some(proof) = &facts.proof {
                        let room = vec2(ui.available_width() * 0.4, FACT_ROW);
                        ui.allocate_ui_with_layout(
                            room,
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| fact(ui, proof, t.strong),
                        );
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        fact(ui, change, t.fg2);
                    });
                });
            });
        }
        if open {
            self.open_changes();
        }
    }

    fn open_changes(&mut self) {
        self.work.change_open = true;
        self.canvas.selected_edge = None;
        self.layout.show();
    }

    /// Puts an earlier version of the run on the canvas, or the current one.
    pub(super) fn show_version(&mut self, version: Option<i64>) -> Result<()> {
        let id = self.work.run_id.context("没有选中运行")?;
        self.work.shown = version.filter(|v| *v != self.work.plan);
        let saved = self
            .session()
            .map_or_else(Default::default, |s| s.positions().0);
        let (view, mut canvas) = self.draw_run(id, &saved)?;
        canvas.keep_view(&self.canvas);
        self.canvas = canvas;
        self.work.view = Some(view);
        self.work.inspect = Default::default();
        self.work.follow = false;
        self.sync_inspector()
    }

    /// The version on show of a run, drawn: nodes where they were in the
    /// versions before, the new and changed ones marked.
    pub(super) fn draw_run(
        &self,
        id: i64,
        saved: &flow::layout::Layout,
    ) -> Result<(flow::WorkflowView, Canvas)> {
        let db = self.db.as_ref().context("运行库不可用")?;
        let mut version = self.work.shown.unwrap_or(self.work.plan);
        let mut chain = vec![db.definition(id, version)?.view()];
        while version > 1 {
            version = self
                .work
                .revisions
                .iter()
                .find(|r| r.version == Some(version))
                .map_or(1, |r| r.parent);
            chain.insert(0, db.definition(id, version)?.view());
        }
        let layout = canvas::versions_layout(&chain, saved);
        let mut view = chain.pop().context("运行没有定义")?;
        view.layout = layout;
        let mut canvas = Canvas::from_view(&view);
        if let Some(before) = chain.last() {
            canvas.mark(&flow::changed_nodes(before, &view));
        }
        if self.work.shown.is_some() {
            canvas.historic();
        } else {
            canvas.update_steps(&view, &self.work.steps);
        }
        Ok((view, canvas))
    }

    /// Why the plan on show is as it is, what changed, and how that has done.
    pub(super) fn plan_changes(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let viewed = self.work.shown.unwrap_or(self.work.plan);
        let mut show = None;
        egui::ScrollArea::vertical()
            .id_salt(("plan_changes", self.work.run_id, viewed))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match reviewed(&self.work, viewed) {
                            Some(revision) => describe(ui, revision, &mut self.gallery),
                            None => {
                                ui.label(title(t, format!("计划 v{viewed} · 启动时的定义"), 14.));
                            }
                        }
                        if self.work.plan == 1 {
                            return;
                        }
                        ui.add_space(8.);
                        ui.label(title(t, "版本", 12.));
                        let versions = std::iter::once((1, false)).chain(
                            self.work
                                .revisions
                                .iter()
                                .filter_map(|r| Some((r.version?, r.withdrawn))),
                        );
                        for (version, withdrawn) in versions {
                            ui.horizontal(|ui| {
                                let mark = if version == self.work.plan {
                                    " · 当前"
                                } else if withdrawn {
                                    " · 已撤回"
                                } else {
                                    ""
                                };
                                ui.label(format!("v{version}{mark}"));
                                if version != viewed {
                                    let caption = if version == self.work.plan {
                                        "回到当前".to_owned()
                                    } else {
                                        format!("看 v{version} 的图")
                                    };
                                    if button(ui, &caption, ButtonKind::Secondary).clicked() {
                                        show = Some(version);
                                    }
                                }
                            });
                        }
                    });
            });
        if let Some(version) = show {
            let result = self.show_version(Some(version));
            self.report(result);
        }
    }
}

/// What made `version`, or for the first one the last look that left it.
fn reviewed(work: &workspace::Workspace, version: i64) -> Option<&Revision> {
    work.revisions.iter().rfind(|r| {
        if version > 1 {
            r.version == Some(version)
        } else {
            work.plan == 1 && r.source == Author::Ai && !r.withdrawn
        }
    })
}

/// One review or version: the three questions about it.
fn describe(ui: &mut Ui, revision: &Revision, gallery: &mut gallery::Gallery) {
    let t = theme(ui.ctx());
    let head = revision.version.map_or_else(
        || format!("复核 · {}", revision.verdict.as_str()),
        |v| format!("计划 v{v}（基于 v{}）", revision.parent),
    );
    ui.label(title(t, head, 14.));
    ui.weak(format!(
        "{} · {}",
        revision.source.as_str(),
        revision.created
    ));
    ui.add_space(8.);
    ui.label(title(t, "为什么改", 12.));
    prose_block(ui, ("reason", &revision.created), &revision.reason);
    let evidence: Vec<(&str, &str)> = revision
        .evidence
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["name"].as_str()?, item["path"].as_str()?)))
        .collect();
    // The pictures among it, to be compared together.
    let shots: Vec<_> = evidence
        .iter()
        .filter(|(_, path)| gallery.is_picture(Path::new(path)))
        .map(|(name, path)| gallery::Shot {
            caption: (*name).to_owned(),
            path: path.into(),
            fingerprint: None,
        })
        .collect();
    let mut clicked = None;
    for (name, path) in evidence {
        egui::CollapsingHeader::new(format!("依据 {name}"))
            .id_salt(("evidence", &revision.created, name))
            .show(ui, |ui| {
                if let Some(index) = shots.iter().position(|s| s.path == Path::new(path)) {
                    if gallery.thumbnails(ui, &shots[index..=index]).is_some() {
                        clicked = Some(index);
                    }
                    return;
                }
                let text = std::fs::read(path)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_else(|e| format!("无法读取 {path}：{e}"));
                prose_block(ui, ("evidence", name), &text);
            });
    }
    if let Some(index) = clicked {
        gallery.open(shots, index);
    }
    if revision.version.is_some() {
        ui.add_space(8.);
        ui.label(title(t, "改了什么", 12.));
        for change in revision.changes.as_array().into_iter().flatten() {
            ui.label(format!("• {}", change.as_str().unwrap_or_default()));
        }
        if !revision.diff.is_empty() {
            egui::CollapsingHeader::new("逐行差异")
                .id_salt(("diff", &revision.created))
                .show(ui, |ui| code_block(ui, "plan_diff", &revision.diff));
        }
    }
    if !revision.expected.is_empty() {
        ui.add_space(8.);
        ui.label(title(t, "有没有用", 12.));
        ui.label(format!("预期：{}", revision.expected));
        if let Some(outcome) = revision.outcome {
            ui.label(format!("实测：{}", outcome.as_str()));
        }
    }
}
