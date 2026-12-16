use super::*;
use crate::project::ContextSourceKind;
use egui::{FontId, Sense, TextEdit, Ui, pos2};

/// What marks a timeline entry.
enum Marker<'a> {
    Ring,
    Icon(&'a str),
}

impl App {
    pub(super) fn inspector(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        egui::SidePanel::right("inspector")
            .default_width(RIGHT_WIDTH)
            .width_range(248.0..=(ctx.available_rect().width() - 440.).clamp(248., 520.))
            .resizable(true)
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 1,
                right: 5,
                top: 0,
                bottom: 5,
            }))
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.painter().rect_stroke(
                    ui.max_rect(),
                    6,
                    Stroke::new(1.0_f32, t.groove),
                    egui::StrokeKind::Inside,
                );
                let selected = self.node(self.selected).cloned();
                let turn = selected.as_ref().filter(|n| n.kind == "Turn").map(|n| n.id);
                let mut counts = (None, None);
                if let Some(id) = turn {
                    let loaded = self.load_turn(id);
                    self.report(loaded);
                    counts = (
                        self.events.as_ref().map(|(_, rows)| rows.len()),
                        self.turn_context
                            .as_ref()
                            .and_then(|(_, c)| c.sources.as_ref())
                            .map(Vec::len),
                    );
                }
                self.tabs(ui, counts);
                egui::ScrollArea::vertical()
                    .id_salt((self.selected, self.tab))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(8, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().text_edit_width = ui.available_width();
                                ui.spacing_mut().combo_width = ui.available_width();
                                let r = match self.tab {
                                    Tab::Board => {
                                        if let Some(module) = selected {
                                            self.issue_board(ui, &module);
                                        }
                                        Ok(())
                                    }
                                    Tab::Detail => self.detail_tab(ui, selected),
                                    Tab::Process => {
                                        self.process_tab(ui, selected);
                                        Ok(())
                                    }
                                    Tab::Context => {
                                        self.context_tab(ui, selected);
                                        Ok(())
                                    }
                                };
                                self.report(r);
                            });
                    });
            });
    }

    /// Execution events and recorded context are cached per turn.
    fn load_turn(&mut self, id: i64) -> Result<()> {
        if self.events.as_ref().is_none_or(|(cached, _)| *cached != id) {
            let rows = self
                .p()?
                .db
                .prepare("SELECT body FROM events WHERE node=? ORDER BY rowid")?
                .query_map([id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            self.events = Some((id, rows));
        }
        if self
            .turn_context
            .as_ref()
            .is_none_or(|(cached, _)| *cached != id)
        {
            self.turn_context = Some((id, self.p()?.turn_context(id)?));
        }
        Ok(())
    }

    fn tabs(&mut self, ui: &mut Ui, (events, sources): (Option<usize>, Option<usize>)) {
        let t = theme(ui.ctx());
        ui.horizontal(|ui| {
            ui.add_space(6.);
            ui.spacing_mut().item_spacing.x = 4.;
            let standard = [
                (Tab::Detail, "详情", None),
                (Tab::Process, "执行过程", events),
                (Tab::Context, "上下文", sources),
            ];
            let module_tabs;
            let tabs = if let Some(module) = self.node(self.selected).filter(|n| n.kind == "Module")
            {
                let (_, total) = self.canvas.boards.progress(module.id);
                module_tabs = [
                    (Tab::Board, "Issue 看板", Some(total)),
                    (Tab::Detail, "模块详情", None),
                ];
                &module_tabs[..]
            } else {
                &standard[..]
            };
            for &(tab, name, count) in tabs {
                let on = self.tab == tab;
                let color = if on { t.strong } else { t.fg };
                let p = ui.painter();
                let label = p.layout_no_wrap(name.to_owned(), FontId::proportional(13.), color);
                let badge = count
                    .filter(|&n| n > 0)
                    .map(|n| p.layout_no_wrap(n.to_string(), FontId::proportional(11.), t.fg));
                let badge_width = badge.as_ref().map_or(0., |b| b.size().x + 12. + 6.);
                let (rect, response) = ui.allocate_exact_size(
                    vec2(label.size().x + badge_width + 12., PANEL_HEADER),
                    Sense::click(),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name)
                });
                focus_ring(ui, &response);
                let p = ui.painter();
                let text_left = rect.left() + 8.;
                p.galley(
                    pos2(text_left, rect.center().y - label.size().y / 2.),
                    label.clone(),
                    color,
                );
                if let Some(badge) = badge {
                    let chip = Rect::from_min_size(
                        pos2(text_left + label.size().x + 6., rect.center().y - 8.),
                        vec2(badge.size().x + 12., 16.),
                    );
                    p.rect_filled(chip, 8, t.chip);
                    p.galley(chip.center() - badge.size() / 2., badge, t.fg);
                }
                if on {
                    p.rect_filled(
                        Rect::from_min_max(
                            pos2(rect.left(), rect.bottom() - 1.),
                            rect.right_bottom(),
                        ),
                        0,
                        t.accent,
                    );
                }
                if response.clicked() {
                    self.tab = tab;
                }
            }
        });
    }

    fn issue_board(&mut self, ui: &mut Ui, module: &Node) {
        self.node_header(ui, module);
        let t = theme(ui.ctx());
        let groups = self.canvas.boards.groups(module.id);
        ui.add_space(6.);
        if groups.is_empty() {
            ui.label(title(t, "暂无 Issue", 13.));
            ui.colored_label(t.fg2, "版本目标的验收测试失败时，Issue 会自动出现在这里。");
            return;
        }
        let scroll = std::mem::take(&mut self.scroll_to_issue);
        for group in groups {
            let color = releases::color(t, group.state);
            ui.add_space(5.);
            ui.horizontal(|ui| {
                ui.label(title(t, group.state.label(), 13.).color(color));
                ui.label(
                    RichText::new(group.issues.len().to_string())
                        .size(12.)
                        .color(t.fg2),
                );
            });
            ui.add_space(2.);
            for issue in &group.issues {
                let selected = self.focused_issue == Some(issue.id);
                let id = ui.id().with(("issue", issue.id));
                let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
                let card = egui::Frame::new()
                    .inner_margin(10)
                    .corner_radius(6)
                    .fill(if selected {
                        t.sel
                    } else if hovered {
                        t.hover
                    } else {
                        t.card
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if selected { t.accent } else { t.groove },
                    ))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("#{}  ·  V{}", issue.id, issue.version))
                                    .size(12.)
                                    .color(t.fg2),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(RichText::new("查看版本 ↗").size(12.).color(t.accent));
                                },
                            );
                        });
                        ui.add(egui::Label::new(&issue.title).wrap().selectable(false));
                    });
                let response = ui.interact(card.response.rect, id, Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        self.job.is_none(),
                        &issue.title,
                    )
                });
                focus_ring(ui, &response);
                if selected && scroll {
                    response.scroll_to_me(Some(egui::Align::Center));
                }
                if self.job.is_some() {
                    response.on_hover_text("请等待本轮结束后查看版本");
                } else if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.focused_issue = Some(issue.id);
                    self.releases.select(issue.version);
                }
                ui.add_space(4.);
            }
        }
    }

    /// Breadcrumb of clickable ancestors followed by the node's title.
    fn node_header(&mut self, ui: &mut Ui, node: &Node) {
        let t = theme(ui.ctx());
        let mut ids = Vec::new();
        let mut cursor = node.parent;
        while let Some(parent) = self.node(cursor) {
            ids.push((parent.id, parent.title.clone()));
            cursor = parent.parent;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4., 2.);
            let path = ids
                .iter()
                .rev()
                .map(|(_, title)| title.as_str())
                .collect::<Vec<_>>()
                .join(" / ");
            for (id, title) in ids.into_iter().take(1) {
                if ui
                    .link(RichText::new(short(&title, 16)).size(12.).color(t.fg))
                    .on_hover_text(format!("{path}\n在画布中定位 #{id}"))
                    .clicked()
                {
                    self.show_node(id);
                }
                ui.label(RichText::new("/").size(12.).color(t.fg));
            }
            ui.label(RichText::new(format!("#{}", node.id)).size(12.).color(t.fg));
        });
        ui.add_space(2.);
        ui.add(egui::Label::new(title(t, first_line(&node.title), 14.)).wrap())
            .on_hover_text(&node.title);
        if node.title.trim_end().lines().nth(1).is_some() {
            egui::CollapsingHeader::new(RichText::new("本轮要求").color(t.fg2))
                .id_salt(("full_title", node.id))
                .icon(disclosure)
                .default_open(false)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(node.title.trim_end()).selectable(true));
                });
        }
    }

    fn detail_tab(&mut self, ui: &mut Ui, selected: Option<Node>) -> Result<()> {
        let t = theme(ui.ctx());
        let Some(n) = selected else {
            if !self.creating_module {
                ui.label(title(t, "选择节点，查看详情", 16.));
                ui.add_space(4.);
                ui.label(
                    RichText::new("在画布或最近对话中选择任务，查看执行结果、上下文，或继续派生。")
                        .color(t.fg2),
                );
                ui.add_space(7.);
                if button(ui, "新建模块", Kind::Secondary).clicked() {
                    self.new_module(ui.ctx());
                }
                return Ok(());
            }
            ui.label(title(t, "新建模块", 14.));
            ui.add(
                TextEdit::singleline(&mut self.title)
                    .id(egui::Id::new("module_name"))
                    .margin(vec2(8., 6.))
                    .hint_text("模块名称"),
            );
            let can_add = self.project.is_some() && !self.title.trim().is_empty();
            if ui
                .add_enabled_ui(can_add, |ui| button(ui, "添加到架构图", Kind::Primary))
                .inner
                .clicked()
            {
                self.add(None)?;
            }
            return Ok(());
        };
        self.node_header(ui, &n);
        if let Some(source) = self.sources.get(&n.id) {
            ui.add_space(5.);
            ui.colored_label(t.fg, &source.summary);
            egui::CollapsingHeader::new(format!("建图依据 · {} 个源码文件", source.file_count))
                .id_salt(("module_source", n.id))
                .default_open(true)
                .show(ui, |ui| {
                    if let Some(doc) = &source.document {
                        ui.label(RichText::new(doc).size(12.).color(t.accent));
                    }
                    for file in &source.files {
                        ui.label(RichText::new(file).size(12.).color(t.fg2));
                    }
                    if !source.symbols.is_empty() {
                        ui.label(format!("主要类型  {}", source.symbols.join("、")));
                    }
                    if !source.dependencies.is_empty() {
                        ui.label(RichText::new("扫描到的引用").color(t.fg2));
                        for (name, at) in &source.dependencies {
                            ui.label(format!("→ {name}  ·  {at}"));
                        }
                    }
                });
        }
        let mut release = None;
        for v in self
            .releases
            .plan
            .versions
            .iter()
            .filter(|v| v.node == n.id && v.issue.is_none())
        {
            ui.add_space(5.);
            let label = format!("V{} · {}　查看版本 ↗", v.id, v.state.label());
            if ui
                .add_enabled_ui(self.job.is_none(), |ui| ui.link(label))
                .inner
                .clicked()
            {
                release = Some(v.id);
            }
            if !v.note.is_empty() {
                ui.label(&v.note);
            }
        }
        if let Some(id) = release {
            self.releases.select(id);
        }
        let turn = n.kind == "Turn";
        let done = turn && n.status == "已完成";
        let dir = self.workdir(n.id)?;
        let has_workdir = turn && dir.is_dir();
        if turn {
            ui.add_space(5.);
            let summary = result_summary(&n);
            ui.horizontal_wrapped(|ui| {
                ui.label(title(t, &summary, 13.).color(status_color(t, &n.status)));
            });
            ui.add_space(4.);
            if done {
                ui.horizontal_wrapped(|ui| {
                    if button(ui, "继续派生", Kind::Primary).clicked() {
                        self.pinned_parent = Some(n.id);
                        self.canvas.focus(n.id);
                        ui.ctx()
                            .memory_mut(|m| m.request_focus(egui::Id::new("turn_prompt")));
                    }
                    if button(ui, "查看差异", Kind::Secondary).clicked() {
                        let r = self.diff(&n);
                        self.report(r);
                    }
                    ui.menu_button("更多", |ui| {
                        if ui.button("设为比较起点").clicked() {
                            self.compare = Some(n.id);
                            ui.close_menu();
                        }
                        if has_workdir && ui.button("打开工作副本").clicked() {
                            let r = self.open_workdir(n.id);
                            self.report(r);
                            ui.close_menu();
                        }
                        if ui.button("在画布中聚焦").clicked() {
                            self.canvas.focus(n.id);
                            ui.close_menu();
                        }
                    });
                });
            }
            if n.status == "待保存" && button(ui, "保存工作副本为快照", Kind::Primary).clicked()
            {
                let snapshot = project::snapshot(&dir)?;
                self.p()?
                    .finish(n.id, Ok(("已保存手动修改".into(), snapshot)))?;
                self.reload()?;
                return Ok(());
            }
            ui.add_space(5.);
            ui.separator();
            ui.add_space(4.);
            egui::Grid::new("props")
                .num_columns(2)
                .min_col_width(64.)
                .spacing(vec2(8., 3.))
                .show(ui, |ui| {
                    ui.label(RichText::new("执行方式").size(12.).color(t.fg2));
                    ui.add(egui::Label::new(RichText::new(&n.route).size(13.)).wrap());
                    ui.end_row();
                    if !n.snapshot.is_empty() {
                        ui.label(RichText::new("快照").size(12.).color(t.fg2));
                        ui.monospace(&n.snapshot[..8]);
                        ui.end_row();
                    }
                    if done && let Some(id) = self.compare {
                        ui.label(RichText::new("比较起点").size(12.).color(t.fg2));
                        ui.horizontal(|ui| {
                            ui.label(format!("#{id}"));
                            if icon_button_with(ui, icon::X, "清除比较起点", 20., false).clicked()
                            {
                                self.compare = None;
                            }
                        });
                        ui.end_row();
                    }
                });
            ui.add_space(7.);
            if !n.reply.is_empty() {
                if n.route == Route::RustTests.name() {
                    egui::CollapsingHeader::new("执行日志")
                        .id_salt(("result_log", n.id))
                        .icon(disclosure)
                        .default_open(n.status == "失败")
                        .show(ui, |ui| {
                            if button(ui, "复制日志", Kind::Ghost).clicked() {
                                ui.ctx().copy_text(n.reply.clone());
                            }
                            code_block(ui, ("reply", n.id), &n.reply);
                        });
                } else {
                    ui.label(title(t, "执行结果", 12.));
                    ui.add_space(4.);
                    prose_block(ui, ("reply", n.id), &n.reply);
                }
                ui.add_space(5.);
            }
            tool_settings::draw_result(ui, &dir);
            if done {
                egui::CollapsingHeader::new("保存执行结论")
                    .icon(disclosure)
                    .id_salt(("turn_decision", n.id))
                    .default_open(!n.decision.is_empty())
                    .show(ui, |ui| {
                        ui.text_edit_multiline(&mut self.decision);
                        ui.horizontal_wrapped(|ui| {
                            ui.radio_value(&mut self.decision_scope, DecisionScope::Task, "本任务")
                                .on_hover_text("今后执行此任务的各个分支都会收到此结论");
                            ui.radio_value(
                                &mut self.decision_scope,
                                DecisionScope::Module,
                                "整个模块",
                            )
                            .on_hover_text("今后执行此模块中的所有任务都会收到此结论");
                        });
                        if button(ui, "保存此轮结论", Kind::Secondary).clicked() {
                            let result = self.save_decision(n.id, self.decision_scope);
                            self.report(result);
                        }
                    });
            }
            return Ok(());
        }
        ui.add_space(7.);
        let turns = self
            .nodes
            .iter()
            .filter(|c| c.parent == Some(n.id) && c.kind == "Turn");
        if turns.clone().next().is_some() {
            ui.label(title(t, "执行轮次", 12.));
            let mut chosen = None;
            for child in turns.rev() {
                if row(
                    ui,
                    false,
                    Lead::Status(&child.status),
                    first_line(&child.title),
                    Some(&format!("#{}", child.id)),
                    &[],
                )
                .on_hover_text(format!("{} · #{}\n{}", child.status, child.id, child.title))
                .clicked()
                {
                    chosen = Some(child.id);
                }
            }
            if let Some(id) = chosen {
                self.show_node(id);
            }
        } else {
            ui.label(RichText::new("新建子任务").color(t.fg2));
            ui.add(
                TextEdit::singleline(&mut self.title)
                    .margin(vec2(8., 6.))
                    .hint_text("任务目标"),
            );
            if ui
                .add_enabled_ui(!self.title.trim().is_empty(), |ui| {
                    button(ui, "创建子任务", Kind::Primary)
                })
                .inner
                .clicked()
            {
                self.add(Some(&n))?;
                return Ok(());
            }
            ui.add_space(5.);
        }
        if n.kind == "Module" {
            egui::CollapsingHeader::new("模块职责与约束")
                .icon(disclosure)
                .id_salt("module_rule")
                .show(ui, |ui| {
                    ui.text_edit_multiline(&mut self.decision);
                    if button(ui, "保存模块约束", Kind::Secondary).clicked() {
                        let r = self.save_decision(n.id, DecisionScope::Module);
                        self.report(r);
                    }
                });
            ui.add_space(5.);
            ui.label(RichText::new("依赖模块").color(t.fg2));
            let options: Vec<_> = self
                .nodes
                .iter()
                .filter(|p| p.kind == "Module" && p.id != n.id)
                .map(|p| (p.id, p.title.clone()))
                .collect();
            egui::ComboBox::from_id_salt("dependency")
                .icon(caret)
                .selected_text(
                    self.node(self.link_to)
                        .map(|p| p.title.as_str())
                        .unwrap_or("选择模块"),
                )
                .show_ui(ui, |ui| {
                    for (id, title) in options {
                        ui.selectable_value(&mut self.link_to, Some(id), title);
                    }
                });
            if let Some(target) = self.link_to {
                let exists = self.links.contains(&(n.id, target));
                if button(
                    ui,
                    if exists {
                        "移除依赖"
                    } else {
                        "连接依赖"
                    },
                    Kind::Secondary,
                )
                .clicked()
                {
                    self.p()?.set_dependency(n.id, target, !exists)?;
                    self.reload()?;
                }
            }
        }
        Ok(())
    }

    fn process_tab(&mut self, ui: &mut Ui, selected: Option<Node>) {
        let t = theme(ui.ctx());
        let Some(n) = selected.filter(|n| n.kind == "Turn") else {
            ui.label(RichText::new("选择一个执行轮次查看执行过程。").color(t.fg2));
            return;
        };
        self.node_header(ui, &n);
        ui.add_space(5.);
        let mut markers = Vec::new();
        ui.spacing_mut().item_spacing.y = 6.;
        if let Some((_, rows)) = self.events.as_ref().filter(|(id, _)| *id == n.id) {
            for body in rows {
                markers.push(entry(ui, t, Marker::Ring, |ui| {
                    ui.add(egui::Label::new(body).wrap());
                }));
            }
        }
        let mut answer = None;
        if let Some(j) = self.job.as_mut().filter(|j| j.id == n.id) {
            if !j.reply.is_empty() {
                markers.push(entry(ui, t, Marker::Icon(icon::CHAT_TEXT), |ui| {
                    ui.label(RichText::new("回复").color(t.fg2));
                    ui.add(egui::Label::new(&j.reply).selectable(true));
                }));
            }
            if let Some(p) = &j.permission {
                markers.push(entry(ui, t, Marker::Icon(icon::LOCK_SIMPLE), |ui| {
                    ui.add(egui::Label::new(&p.title).wrap());
                    egui::Frame::new()
                        .fill(t.well)
                        .stroke(Stroke::new(1.0f32, t.groove))
                        .corner_radius(5)
                        .inner_margin(9)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 8.;
                            code_block(ui, "permission", &p.details);
                            ui.horizontal_wrapped(|ui| {
                                for (i, (id, name)) in p.options.iter().enumerate() {
                                    let kind = if i == 0 {
                                        Kind::Primary
                                    } else {
                                        Kind::Secondary
                                    };
                                    if button(ui, name, kind).clicked() {
                                        answer = Some(Some(id.clone()));
                                    }
                                }
                                if button(ui, "取消本次请求", Kind::Ghost).clicked() {
                                    answer = Some(None);
                                }
                            });
                        });
                }));
                markers.push(entry(ui, t, Marker::Ring, |ui| {
                    ui.label(RichText::new("等待你的决定").color(t.fg2));
                }));
            }
            if let Some(answer) = answer {
                if let Some(p) = j.permission.take() {
                    let _ = p.decision.send(answer);
                }
            }
        }
        if markers.is_empty() {
            ui.label(RichText::new("暂无执行记录。").color(t.fg2));
        }
        for pair in markers.windows(2) {
            ui.painter().vline(
                pair[0].x,
                (pair[0].y + 7.)..=(pair[1].y - 7.),
                Stroke::new(1.0f32, t.wire),
            );
        }
    }

    fn context_tab(&mut self, ui: &mut Ui, selected: Option<Node>) {
        let t = theme(ui.ctx());
        let Some(n) = selected.filter(|n| n.kind == "Turn") else {
            ui.label(RichText::new("选择一个执行轮次查看本轮上下文。").color(t.fg2));
            return;
        };
        self.node_header(ui, &n);
        ui.add_space(5.);
        let mut focus = None;
        if let Some((_, context)) = self.turn_context.as_ref().filter(|(id, _)| *id == n.id) {
            if let Some(sources) = &context.sources {
                for source in sources {
                    ui.push_id((source.node_id, source.kind as u8), |ui| {
                        let kind = match source.kind {
                            ContextSourceKind::Ancestor => "分支历史",
                            ContextSourceKind::TaskDecision => "任务结论",
                            ContextSourceKind::ModuleDecision => "模块结论",
                            ContextSourceKind::ModuleRule => "模块约束",
                            ContextSourceKind::BudgetNotice => "上下文限制",
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(kind).size(12.).color(t.fg2));
                            if source.kind != ContextSourceKind::BudgetNotice
                                && ui
                                    .link(format!("#{} · {}", source.node_id, source.title))
                                    .on_hover_text("在画布中定位来源")
                                    .clicked()
                            {
                                focus = Some(source.node_id);
                            }
                        });
                        let text = source.text.trim_end();
                        prose_block(ui, "source", text);
                        ui.add_space(10.);
                    });
                }
                egui::CollapsingHeader::new("完整输入")
                    .icon(disclosure)
                    .show(ui, |ui| {
                        code_block(ui, "input", &context.input);
                    });
            } else {
                ui.label(
                    RichText::new("此轮在记录上下文来源前创建。")
                        .size(12.)
                        .color(t.fg2),
                );
                ui.add_space(4.);
                ui.label(title(t, "历史上下文", 12.));
                prose_block(ui, "legacy_context", &context.input);
            }
        }
        if let Some(id) = focus {
            self.show_node(id);
            ui.ctx().request_repaint();
        }
    }
}

/// One timeline row: an 18 px marker column and its body. Returns the
/// marker's center so rows can be joined by the timeline rule.
fn entry(ui: &mut Ui, t: &Theme, marker: Marker, body: impl FnOnce(&mut Ui)) -> Pos2 {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 9.;
        let (rect, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
        match marker {
            Marker::Ring => {
                ui.painter()
                    .circle_stroke(rect.center(), 3.5, Stroke::new(1.3f32, t.fg2));
            }
            Marker::Icon(symbol) => glyph(ui.painter(), rect.center(), symbol, 14., t.fg2, false),
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            body(ui);
        });
        rect.center()
    })
    .inner
}

/// Only derive a test count from Cargo's recorded successful result lines.
fn result_summary(node: &Node) -> String {
    if node.status == "已完成" && node.route == Route::RustTests.name() {
        let passed: usize = node
            .reply
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("test result: ok. ")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .sum();
        if passed > 0 {
            format!("测试通过 · {passed} 项")
        } else {
            "测试执行完成".into()
        }
    } else {
        match node.status.as_str() {
            "已完成" => "执行完成".into(),
            "失败" => "执行失败 · 查看下方结果".into(),
            other => other.to_owned(),
        }
    }
}
