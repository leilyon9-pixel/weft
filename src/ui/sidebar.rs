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
        let scan_label = if self.scan.is_some() {
            "读取文档和代码…"
        } else if self.nodes.is_empty() {
            "生成初始图"
        } else {
            "扫描补全工程图"
        };
        if ui
            .add_enabled_ui(self.scan.is_none() && self.job.is_none(), |ui| {
                row(
                    ui,
                    false,
                    Lead::Icon(icon::TREE_STRUCTURE),
                    scan_label,
                    None,
                    &[],
                )
            })
            .inner
            .on_hover_text(
                "扫描本地设计文档和源码，添加缺少的模块和依赖。保留已有节点、布局和人工约束。",
            )
            .clicked()
        {
            self.scan_project(true);
        }
        if row(
            ui,
            false,
            Lead::Icon(icon::PLUS),
            "新建模块",
            None,
            &["Ctrl", "N"],
        )
        .clicked()
        {
            self.new_module(ui.ctx());
        }
        let open = ui
            .add_enabled_ui(self.job.is_none(), |ui| {
                row(ui, false, Lead::Icon(icon::FOLDER), "打开工程", None, &[])
            })
            .inner;
        if open.clicked() {
            self.opening = true;
        }
        let mut chosen = None;
        let turns: Vec<_> = self
            .nodes
            .iter()
            .rev()
            .filter(|n| n.kind == "Turn")
            .take(5)
            .map(|n| (n.id, n.title.clone(), n.status.clone()))
            .collect();
        if !turns.is_empty() {
            ui.add_space(8.);
            if group_header(ui, "最近对话", Some(self.recent_open)).clicked() {
                self.recent_open = !self.recent_open;
            }
            if self.recent_open {
                for (id, title, status) in turns {
                    let label = if status == "已完成" {
                        format!("#{id}")
                    } else {
                        status.clone()
                    };
                    if row(
                        ui,
                        self.selected == Some(id),
                        Lead::Status(&status),
                        &title,
                        Some(&label),
                        &[],
                    )
                    .on_hover_text(format!("{title}\n{status} · #{id}"))
                    .clicked()
                    {
                        chosen = Some(id);
                    }
                }
            }
        }
        let modules: Vec<_> = self
            .nodes
            .iter()
            .filter(|n| n.kind == "Module")
            .map(|n| (n.id, n.title.clone()))
            .collect();
        if !modules.is_empty() {
            ui.add_space(8.);
            group_header(ui, "模块", None);
            for (id, title) in modules {
                if row(
                    ui,
                    self.selected == Some(id),
                    Lead::Icon(icon::CUBE),
                    &title,
                    None,
                    &[],
                )
                .on_hover_text(&title)
                .clicked()
                {
                    chosen = Some(id);
                }
            }
        }
        if let Some(id) = chosen {
            self.show_node(id);
        }
    }
}

/// Section labels share a compact weight and a persistent disclosure affordance.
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
