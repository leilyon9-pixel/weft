use super::*;
use egui::{Color32, Ui};
use pinode::cycle::{self, Action, Plan, Spec, State, Version};

#[derive(Default)]
pub(super) struct Panel {
    pub open: bool,
    pub plan: Plan,
    selected: Option<usize>,
    adding: bool,
    module: String,
    goal: String,
    test: String,
    review: bool,
    correction: String,
    reason: String,
    error: String,
    activity: String,
    job: Option<Worker>,
}

struct Worker {
    cancel: cycle::Stop,
    events: Receiver<String>,
    done: Receiver<Result<Plan>>,
    adding: bool,
}

impl Panel {
    pub(super) fn select(&mut self, id: usize) {
        self.open = true;
        self.adding = false;
        self.selected = Some(id);
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancel(&self) {
        if let Some(w) = &self.job {
            w.cancel.store(true, Ordering::Relaxed)
        }
    }
    fn run(&mut self, root: PathBuf, action: Action) {
        if self.busy() {
            return;
        }
        let adding = matches!(action, Action::Add(_));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (tx, events) = mpsc::channel();
        let (finish, done) = mpsc::channel();
        self.error.clear();
        self.activity = "正在读取工程…".into();
        self.job = Some(Worker {
            cancel,
            events,
            done,
            adding,
        });
        thread::spawn(move || {
            let result =
                Project::open_cli(&root).and_then(|p| cycle::dispatch(&p, action, stop, &tx));
            let _ = finish.send(result);
        });
    }
    pub fn poll(&mut self) -> bool {
        let Some(w) = &self.job else { return false };
        for msg in w.events.try_iter() {
            self.activity = msg;
        }
        match w.done.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => self.error = "后台任务中断，请复验后继续".into(),
            Ok(Err(e)) => self.error = format!("{e:#}"),
            Ok(Ok(plan)) => {
                if w.adding {
                    self.goal.clear();
                    self.test.clear();
                    self.review = false;
                    self.adding = false;
                    self.selected = plan.versions.last().map(|v| v.id);
                } else {
                    self.selected = None;
                }
                self.correction.clear();
                self.reason.clear();
                self.plan = plan;
            }
        }
        self.job = None;
        true
    }
}

pub(super) fn color(t: &Theme, s: State) -> Color32 {
    match s {
        State::Delivered => t.ok,
        State::NeedsChange | State::Interrupted | State::Blocked => t.fail,
        State::Planned => t.fg2,
        _ => t.run,
    }
}

fn field(ui: &mut Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(f32::INFINITY)
            .margin(vec2(9., 7.))
            .hint_text(hint),
    );
}

impl App {
    pub(super) fn release_workspace(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        let panel = &mut self.releases;
        let current = panel.plan.current().map(|v| v.id);
        let selected = panel
            .selected
            .or(current)
            .or_else(|| panel.plan.versions.last().map(|v| v.id));
        let busy = panel.busy();
        let mut action = None;
        let mut reveal = None;
        egui::SidePanel::left("release_list")
            .default_width(288.)
            .width_range(220.0..=340.0)
            .frame(egui::Frame::new().fill(t.well).inner_margin(14))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(title(t, "版本计划", 18.));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(!busy, |ui| button(ui, "＋ 新版本", Kind::Primary))
                            .inner
                            .clicked()
                        {
                            panel.adding = true;
                        }
                    });
                });
                ui.add_space(5.);
                ui.colored_label(t.fg2, panel.plan.progress());
                ui.add_space(12.);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for v in &panel.plan.versions {
                        let active = selected == Some(v.id) && !panel.adding;
                        let row = egui::Frame::new()
                            .inner_margin(11)
                            .corner_radius(6)
                            .fill(if active { t.sel } else { t.card })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if active { t.accent } else { t.groove },
                            ))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(title(t, format!("V{}", v.id), 13.));
                                    ui.colored_label(color(t, v.state), v.state.label());
                                    if current == Some(v.id) {
                                        ui.colored_label(t.accent, "当前");
                                    }
                                });
                                ui.add(egui::Label::new(&v.spec.goal).truncate())
                                    .on_hover_text(&v.spec.goal);
                                let issue = v
                                    .issue
                                    .map(|n| format!("  ·  Issue #{n}"))
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("{}{issue}", v.spec.module))
                                            .color(t.fg2)
                                            .size(12.),
                                    )
                                    .truncate(),
                                );
                            });
                        if ui
                            .interact(
                                row.response.rect,
                                ui.id().with(("version", v.id)),
                                egui::Sense::click(),
                            )
                            .clicked()
                        {
                            panel.selected = Some(v.id);
                            panel.adding = false;
                        }
                        ui.add_space(7.);
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.shell).inner_margin(22))
            .show(ctx, |ui| {
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        if button(ui, "停止", Kind::Secondary).clicked() {
                            panel.cancel();
                        }
                        ui.add(egui::Label::new(&panel.activity).truncate());
                    });
                }
                if !panel.error.is_empty() {
                    ui.colored_label(t.fail, &panel.error);
                }
                let scroll = egui::ScrollArea::vertical().id_salt((
                    "release_detail",
                    selected,
                    panel.adding,
                ));
                scroll.show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(880.));
                    ui.spacing_mut().item_spacing.y = 9.;
                    ui.add_enabled_ui(!busy, |ui| {
                        if panel.adding || selected.is_none() {
                            action = panel.add_form(ui, &self.nodes);
                        } else if let Some(id) = selected {
                            panel.detail(ui, id, &mut action, &mut reveal);
                        }
                    });
                });
            });
        if let Some(a) = action {
            panel.run(self.project.as_ref().unwrap().root.clone(), a)
        }
        if let Some(id) = reveal {
            panel.open = false;
            self.show_node(id);
        }
    }
}
fn controls(
    ui: &mut Ui,
    v: &Version,
    correction: &mut String,
    reason: &mut String,
    action: &mut Option<Action>,
) {
    let t = theme(ui.ctx());
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if v.state == State::Reviewing && button(ui, "体验通过，继续", Kind::Primary).clicked()
        {
            *action = Some(Action::Confirm(v.id))
        }
        if v.state == State::NeedsChange {
            if button(ui, "用 Pi 修改并复验", Kind::Primary).clicked() {
                *action = Some(Action::Pi(v.id))
            }
            #[cfg(any(windows, target_os = "macos"))]
            if button(ui, "选择本地补丁", Kind::Secondary).clicked() {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("Git 补丁", &["patch", "diff"])
                    .pick_file()
                {
                    *action = Some(Action::Patch(v.id, file));
                }
            }
        }
        if button(
            ui,
            "检查并推进",
            if v.state == State::Planned {
                Kind::Primary
            } else {
                Kind::Secondary
            },
        )
        .clicked()
        {
            *action = Some(Action::Check);
        }
    });
    ui.colored_label(
        t.fg2,
        match v.state {
            State::NeedsChange => {
                "Pi 或补丁直接修改当前工作区，不自动提交。也可自行编辑后点击「检查并推进」。"
            }
            State::Reviewing => "请体验已验收的版本。工作区变化后需复验。",
            State::Blocked => "检查日志和测试名，修正后重新验收。",
            State::Interrupted | State::Working | State::Checking => {
                "若上次意外中断，请核对已有改动，先复验再决定是否重试。"
            }
            _ => "按计划依次验收，遇到待修改、未能验证或待体验就暂停。",
        },
    );
    if v.issue.is_none() && matches!(v.state, State::Planned | State::Blocked) {
        ui.collapsing("更正测试名", |ui| {
            field(ui, "完整测试名", correction, &v.spec.test);
            if button(ui, "保存测试名", Kind::Secondary).clicked() {
                *action = Some(Action::Correct(v.id, correction.clone()))
            }
        });
    }
    if !matches!(v.state, State::Reviewing | State::Interrupted) {
        ui.collapsing("调整顺序", |ui| {
            field(
                ui,
                "将本版后移至末尾的原因",
                reason,
                "请先确认后续目标可以独立交付",
            );
            if button(ui, "后移并记录", Kind::Secondary).clicked() {
                *action = Some(Action::Defer(v.id, reason.clone()))
            }
        });
    }
}

impl Panel {
    fn add_form(&mut self, ui: &mut Ui, nodes: &[Node]) -> Option<Action> {
        let t = theme(ui.ctx());
        let mut action = None;
        ui.label(title(t, "下一版，用户能体验到什么？", 21.));
        ui.colored_label(
            t.fg2,
            "先记录目标和独立测试。只有目标测试实际失败，才在模块看板中创建 Issue。",
        );
        ui.add_space(6.);
        field(
            ui,
            "负责节点",
            &mut self.module,
            "已有模块名，或新建一个模块",
        );
        ui.horizontal_wrapped(|ui| {
            for node in nodes.iter().filter(|n| n.kind == "Module") {
                if ui
                    .selectable_label(self.module == node.title, &node.title)
                    .clicked()
                {
                    self.module = node.title.clone();
                }
            }
        });
        field(
            ui,
            "交付目标",
            &mut self.goal,
            "用户可以从版本计划中查看已交付的数量",
        );
        field(
            ui,
            "Rust 验收测试 · 完整名称",
            &mut self.test,
            "cycle::tests::progress",
        );
        ui.colored_label(
            t.fg2,
            "使用工作区内预先编写的单元测试。离线运行 Cargo 的 lib 和 bin 测试，未找到测试会暂停。",
        );
        ui.checkbox(&mut self.review, "通过后等我体验，再继续下一版");
        ui.horizontal(|ui| {
            if button(ui, "加入版本计划", Kind::Primary).clicked() {
                action = Some(Action::Add(Spec {
                    module: self.module.clone(),
                    goal: self.goal.clone(),
                    test: self.test.clone(),
                    review: self.review,
                }));
            }
            if !self.plan.versions.is_empty() && button(ui, "取消", Kind::Ghost).clicked() {
                self.adding = false;
            }
        });

        action
    }

    fn detail(
        &mut self,
        ui: &mut Ui,
        id: usize,
        action: &mut Option<Action>,
        reveal: &mut Option<i64>,
    ) {
        let t = theme(ui.ctx());
        let Some(v) = self.plan.versions.iter().find(|v| v.id == id) else {
            return;
        };
        let current = self.plan.current().map(|v| v.id);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                color(t, v.state),
                format!("V{}    {}", v.id, v.state.label()),
            );
            if ui.link(format!("{}  ↗", v.spec.module)).clicked() {
                *reveal = Some(v.node)
            }
            if let Some(id) = v.issue {
                if ui.link(format!("Issue #{id}  ↗")).clicked() {
                    *reveal = Some(id)
                }
            }
        });
        ui.label(title(t, &v.spec.goal, 21.));
        ui.colored_label(t.fg2, format!("验收  ·  {}", v.spec.test));
        if v.spec.review {
            ui.colored_label(t.run, "此版本需要体验确认");
        }
        if current == Some(v.id) {
            controls(ui, v, &mut self.correction, &mut self.reason, action);
        } else if v.state == State::Planned {
            if let Some(id) = current {
                if button(ui, &format!("转到当前版本 V{id}"), Kind::Secondary).clicked() {
                    self.selected = Some(id);
                }
            }
        }
        if !v.note.is_empty() {
            ui.label(title(t, "交付记录", 15.));
            ui.label(&v.note);
        }

        if !v.history.is_empty() {
            ui.separator();
            ui.label(title(t, "运行与验收证据", 15.));
            if !v.evidence.is_empty() {
                ui.colored_label(t.fg2, format!("工作区指纹  ·  {}", v.evidence));
            }
            for (i, r) in v.history.iter().enumerate().rev() {
                egui::CollapsingHeader::new(format!("{:02}    {}", i + 1, r.event))
                    .id_salt((v.id, i))
                    .default_open(i + 1 == v.history.len() && v.state != State::Delivered)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&r.body).monospace().size(12.))
                                .wrap()
                                .selectable(true),
                        );
                    });
            }
        }
    }
}
