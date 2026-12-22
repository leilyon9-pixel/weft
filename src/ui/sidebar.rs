use super::*;
use egui::{Align2, Sense, Ui, pos2};
use weft::flow::{Run, RunStatus, Wait};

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
        if row(ui, false, Lead::Icon(icon::PLUS), "新对话", None, &[]).clicked() {
            // The conversation must be in view.
            self.layout.max = false;
            self.new_chat();
        }
        if row(ui, false, Lead::Icon(icon::FOLDER), "打开工程", None, &[]).clicked() {
            self.opening = true;
        }
        ui.add_space(8.);
        let waiting: Vec<&Run> = self.work.runs.iter().filter(|r| r.wait.is_some()).collect();
        let open = !self.work.todo_collapsed;
        if group_header(ui, &format!("等我处理  {}", waiting.len()), Some(open)).clicked() {
            self.work.todo_collapsed = open;
        }
        if !open {
            return;
        }
        let mut pick = None;
        for item in &waiting {
            if run_row(ui, item, self.work.run_id == Some(item.id), true).clicked() {
                pick = Some(item.id);
            }
        }
        if waiting.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(9.);
                ui.weak("暂无待办");
            });
        }
        if let Some(id) = pick {
            let result = self.open_run(id);
            self.report(result);
        }
    }
}

/// One run in a list. A to-do leaves out how long it has taken.
pub(super) fn run_row(ui: &mut Ui, item: &Run, selected: bool, todo: bool) -> egui::Response {
    let label = format!("#{}  {}", item.id, item.requirement);
    let secs = item.elapsed_seconds;
    let elapsed = if secs >= 3600 {
        format!("{}h{}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    };
    let state = item.wait.map_or(item.status.as_str(), |w| w.as_str());
    let trailing = if todo {
        state.to_owned()
    } else {
        format!("{state}  {elapsed}")
    };
    let dot = match item.status {
        RunStatus::Done => "通过",
        RunStatus::Waiting if item.wait != Some(Wait::Confirm) => "中断",
        _ => item.status.as_str(),
    };
    let tip = format!(
        "#{} · {}\n{}\n{} · {}\n{}",
        item.id, item.name, item.requirement, item.created, state, item.branch
    );
    row(
        ui,
        selected,
        Lead::Status(dot),
        &label,
        Some(&trailing),
        &[],
    )
    .on_hover_text(tip)
}

pub(super) fn group_header(ui: &mut Ui, text: &str, open: Option<bool>) -> egui::Response {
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
        let caret = if open {
            icon::CARET_DOWN
        } else {
            icon::CARET_RIGHT
        };
        let end = pos2(rect.right() - 14., rect.center().y);
        glyph(p, end, caret, 14., t.fg, false);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), text)
        });
        focus_ring(ui, &response);
        return response.on_hover_text(if open { "折叠" } else { "展开" });
    }
    response
}
