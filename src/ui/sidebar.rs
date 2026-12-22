use super::*;
use egui::{Align2, Sense, Ui, pos2};

impl App {
    pub(super) fn sidebar(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        egui::SidePanel::left("sidebar")
            .default_width(LEFT_WIDTH)
            .width_range(164.0..=(ctx.screen_rect().width() - 720.).clamp(164., 360.))
            .frame(
                egui::Frame::new()
                    .fill(t.shell)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.allocate_ui(vec2(ui.available_width(), PANEL_HEADER), |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.add_space(8.);
                        ui.label(title(t, "工程", 12.));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, icon::ARROWS_CLOCKWISE, "重新读取工作流").clicked()
                            {
                                let result = self.rescan();
                                self.report(result);
                            }
                        });
                    });
                });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        self.sidebar_rows(ui);
                    });
            });
    }

    fn sidebar_rows(&mut self, ui: &mut Ui) {
        if row(ui, false, Lead::Icon(icon::FOLDER), "打开工程", None, &[]).clicked() {
            self.opening = true;
        }
        self.navigation(ui, false);
    }

    pub(super) fn navigation(&mut self, ui: &mut Ui, menu: bool) {
        let count = self.work.runs.iter().filter(|r| r.wait.is_some()).count();
        let role_count = self.work.roles.len();
        let mut workflow = None;
        let mut run = None;
        let mut role_pick: Option<String> = None;
        let mut new_role = false;
        let mut new_blank_wf = false;
        for (i, name) in ["等我处理", "工作流", "共享节点", "运行记录"]
            .iter()
            .enumerate()
        {
            ui.add_space(8.);
            let open = !self.work.collapsed[i];
            let label = if i == 0 {
                format!("{name}  {count}")
            } else if i == 2 {
                format!("{name}  {role_count}")
            } else {
                name.to_string()
            };
            if group_header(ui, &label, Some(open)).clicked() {
                self.work.collapsed[i] = open;
            }
            if !open {
                continue;
            }
            if i == 1 {
                if row(
                    ui,
                    false,
                    Lead::Icon(icon::PLUS),
                    "对话新建工作流",
                    None,
                    &[],
                )
                .clicked()
                {
                    if menu {
                        ui.memory_mut(|m| m.close_popup());
                    }
                    self.editors.role_draft = None;
                    self.begin_architect();
                    return;
                }
                if row(
                    ui,
                    false,
                    Lead::Icon(icon::FILE_PLUS),
                    "新建空白工作流",
                    None,
                    &[],
                )
                .clicked()
                {
                    new_blank_wf = true;
                }
                for entry in &self.work.definitions {
                    let active = self.work.dir.as_ref() == Some(&entry.path)
                        && self.work.run_id.is_none()
                        && self.editors.role_draft.is_none();
                    let lead = if entry.error.is_some() {
                        Lead::Status("中断")
                    } else {
                        Lead::Icon(icon::FLOW_ARROW)
                    };
                    if row(ui, active, lead, &entry.name, None, &[])
                        .on_hover_text(
                            entry
                                .error
                                .clone()
                                .unwrap_or_else(|| entry.path.display().to_string()),
                        )
                        .clicked()
                    {
                        workflow = Some(entry.path.clone());
                    }
                }
                #[cfg(any(windows, target_os = "macos"))]
                if row(
                    ui,
                    false,
                    Lead::Icon(icon::FOLDER_OPEN),
                    "打开共享工作流",
                    None,
                    &[],
                )
                .clicked()
                {
                    workflow = rfd::FileDialog::new()
                        .set_title("选择含 workflow.json 的目录")
                        .pick_folder();
                }
                continue;
            }
            if i == 2 {
                if row(
                    ui,
                    self.editors.role_draft.as_ref().is_some_and(|d| d.is_new),
                    Lead::Icon(icon::PLUS),
                    "新建共享节点",
                    None,
                    &[],
                )
                .clicked()
                {
                    new_role = true;
                }
                for entry in &self.work.roles {
                    let active = self
                        .editors
                        .role_draft
                        .as_ref()
                        .is_some_and(|d| !d.is_new && d.id == entry.id);
                    let trailing = format!("v{}", entry.version);
                    let used = if entry.used_by.is_empty() {
                        "暂未被工作流引用".to_owned()
                    } else {
                        format!(
                            "引用：{}",
                            entry
                                .used_by
                                .iter()
                                .map(|u| format!("{}#{}", u.workflow, u.node))
                                .collect::<Vec<_>>()
                                .join("、")
                        )
                    };
                    let tip = format!(
                        "{}@{} · {}\n{}\n{}",
                        entry.id, entry.version, entry.title, entry.summary, used
                    );
                    if row(
                        ui,
                        active,
                        Lead::Icon(icon::CUBE),
                        &entry.title,
                        Some(&trailing),
                        &[],
                    )
                    .on_hover_text(tip)
                    .clicked()
                    {
                        role_pick = Some(entry.id.clone());
                    }
                }
                if self.work.roles.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(9.);
                        ui.weak("暂无共享节点");
                    });
                }
                continue;
            }
            let mut empty = true;
            for item in self.work.runs.iter().filter(|r| i == 3 || r.wait.is_some()) {
                empty = false;
                let label = format!("#{}  {}", item.id, item.requirement);
                let secs = item.elapsed_seconds;
                let elapsed = if secs >= 3600 {
                    format!("{}h{}m", secs / 3600, secs % 3600 / 60)
                } else {
                    format!("{}:{:02}", secs / 60, secs % 60)
                };
                let state = item.wait.map_or(item.status.as_str(), |w| w.as_str());
                let trailing = if i == 0 {
                    state.to_owned()
                } else {
                    format!("{state}  {elapsed}")
                };
                let dot = match item.status {
                    weft::flow::RunStatus::Done => "通过",
                    weft::flow::RunStatus::Waiting
                        if item.wait != Some(weft::flow::Wait::Confirm) =>
                    {
                        "中断"
                    }
                    _ => item.status.as_str(),
                };
                let tip = format!(
                    "#{} · {}\n{}\n{} · {}\n{}",
                    item.id, item.name, item.requirement, item.created, state, item.branch
                );
                if row(
                    ui,
                    self.work.run_id == Some(item.id),
                    Lead::Status(dot),
                    &label,
                    Some(&trailing),
                    &[],
                )
                .on_hover_text(tip)
                .clicked()
                {
                    run = Some(item.id);
                }
            }
            if empty {
                ui.horizontal(|ui| {
                    ui.add_space(9.);
                    ui.weak(if i == 0 {
                        "暂无待办"
                    } else {
                        "暂无运行"
                    });
                });
            }
        }
        if menu && (run.is_some() || workflow.is_some() || role_pick.is_some() || new_role || new_blank_wf) {
            ui.memory_mut(|m| m.close_popup());
        }
        if new_blank_wf {
            self.editors.new_workflow = Some(roles::NewWorkflowDialog {
                name: String::new(),
                model: "anthropic/claude-sonnet-5-5".into(),
                effort: "medium".into(),
            });
        } else if new_role {
            self.open_new_role_editor();
        } else if let Some(id) = role_pick {
            let result = self.open_role_editor(&id);
            self.report(result);
        } else if let Some(id) = run {
            self.editors.role_draft = None;
            self.show_right = true;
            let result = self.show_run(id);
            self.report(result);
        } else if let Some(path) = workflow {
            self.editors.role_draft = None;
            let result = self.load_workflow(path, None);
            self.report(result);
        }
    }
}

fn group_header(ui: &mut Ui, text: &str, open: Option<bool>) -> egui::Response {
    let t = theme(ui.ctx());
    let sense = if open.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.), sense);
    let p = ui.painter();
    p.text(
        pos2(rect.left() + 9., rect.center().y),
        Align2::LEFT_CENTER,
        text,
        title_font(12.),
        t.strong,
    );
    if let Some(open) = open {
        {
            glyph(
                p,
                pos2(rect.right() - 14., rect.center().y),
                if open {
                    icon::CARET_DOWN
                } else {
                    icon::CARET_RIGHT
                },
                14.,
                t.fg,
                false,
            );
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), text)
        });
        focus_ring(ui, &response);
        return response.on_hover_text(if open { "折叠" } else { "展开" });
    }
    response
}
