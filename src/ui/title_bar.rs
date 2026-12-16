use super::*;
use egui::{Align2, FontId, Sense, Ui, pos2};

impl App {
    pub(super) fn title_bar(&mut self, ctx: &egui::Context, workspace: bool) {
        let t = theme(ctx);
        egui::TopBottomPanel::top("top")
            .exact_height(TITLE_HEIGHT)
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 8,
                right: 0,
                top: 0,
                bottom: 0,
            }))
            .show_separator_line(false)
            .show(ctx, |ui| {
                let bar = ui.max_rect();
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    if workspace
                        && !self.releases.open
                        && icon_button(ui, icon::SIDEBAR_SIMPLE, "切换工程导航 · Ctrl+B").clicked()
                    {
                        self.toggle_sidebar();
                    }
                    if workspace {
                        let label = if self.releases.open {
                            "返回工程图"
                        } else {
                            "版本计划"
                        };
                        if ui
                            .add_enabled_ui(self.job.is_none() && !self.releases.busy(), |ui| {
                                button(ui, label, Kind::Secondary)
                            })
                            .inner
                            .clicked()
                        {
                            self.releases.open = !self.releases.open;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        #[cfg(windows)]
                        chrome::controls(ui);
                        ui.add_space(2.);
                        if workspace
                            && !self.releases.open
                            && icon_button_with(
                                ui,
                                icon::SIDEBAR_SIMPLE,
                                "切换详情 · Ctrl+J",
                                28.,
                                true,
                            )
                            .clicked()
                        {
                            self.show_right = !self.show_right;
                        }
                        self.settings_menu(ui);
                        self.connections_menu(ui);
                        #[cfg(windows)]
                        chrome::drag_region(ui);
                    });
                });
                if workspace {
                    self.command_box(ui, bar);
                }
            });
    }

    /// Project name in the middle of the title bar; clicking switches project.
    fn command_box(&mut self, ui: &mut Ui, bar: Rect) {
        let Some(project) = &self.project else {
            return;
        };
        let t = theme(ui.ctx());
        let rect = Rect::from_center_size(
            bar.center(),
            vec2((bar.width() - 560.).clamp(160., 440.), 24.),
        );
        let response = ui.interact(rect, ui.id().with("command_box"), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, self.job.is_none(), "切换工程")
        });
        let p = ui.painter();
        p.rect(
            rect,
            5,
            if response.hovered() { t.hover } else { t.shell },
            Stroke::new(1.0f32, t.groove),
            egui::StrokeKind::Inside,
        );
        glyph(
            p,
            pos2(rect.left() + 16., rect.center().y),
            icon::FOLDER,
            14.,
            t.fg2,
            false,
        );
        let name = project
            .root
            .file_name()
            .unwrap_or(project.root.as_os_str())
            .to_string_lossy()
            .into_owned();
        line(
            p,
            pos2(rect.left() + 30., rect.center().y),
            &name,
            FontId::proportional(12.),
            t.fg2,
            rect.width() - 64.,
        );
        glyph(
            p,
            pos2(rect.right() - 16., rect.center().y),
            icon::CARET_DOWN,
            12.,
            t.fg2,
            false,
        );
        focus_ring(ui, &response);
        let path = project.root.display().to_string();
        if response
            .on_hover_text(format!("{path}\n点击打开其他工程"))
            .clicked()
            && self.job.is_none()
            && !self.releases.busy()
        {
            self.opening = true;
        }
    }

    fn settings_menu(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let gear = egui::Button::new(RichText::new(icon::GEAR_SIX).size(16.).color(t.fg))
            .stroke(Stroke::NONE)
            .corner_radius(5)
            .min_size(vec2(28., 28.));
        egui::menu::menu_custom_button(ui, gear, |ui| {
            ui.set_width(288.);
            ui.label(RichText::new("主题").size(12.).color(t.fg2));
            ui.horizontal(|ui| {
                for candidate in THEMES {
                    if theme_card(ui, candidate, std::ptr::eq(candidate, t)).clicked() {
                        apply_theme(ui.ctx(), candidate);
                        let saved = save_setting(THEME_SETTING, candidate.key);
                        self.report(saved);
                    }
                }
            });
            let (rule, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.), Sense::hover());
            ui.painter().rect_filled(rule, 0, t.groove);
            ui.menu_button(format!("代码字体    {}", self.font), |ui| {
                for name in CODE_FONTS {
                    if ui.selectable_label(self.font == name, name).clicked() {
                        self.font = name.to_owned();
                        install_fonts(ui.ctx(), name);
                        let saved = save_setting(FONT_SETTING, name);
                        self.report(saved);
                        ui.close_menu();
                    }
                }
            });
            ui.label("界面字体    思源黑体");
        })
        .response
        .on_hover_text("设置");
    }

    fn connections_menu(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        let trigger = egui::Button::new(
            RichText::new(format!("{}  连接", icon::PLUG))
                .size(12.)
                .color(t.fg),
        )
        .fill(t.chip)
        .stroke(Stroke::NONE)
        .corner_radius(3)
        .min_size(vec2(0., 24.));
        egui::menu::menu_custom_button(ui, trigger, |ui| {
            ui.set_width(300.);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let refresh_interval = Duration::from_secs(2);
            if self
                .connection_status
                .as_ref()
                .is_none_or(|(checked, _)| checked.elapsed() >= refresh_interval)
            {
                self.connection_status = Some((
                    std::time::Instant::now(),
                    runner::require_pi_chatgpt().map_err(|e| e.to_string()),
                ));
            }
            ui.ctx().request_repaint_after(refresh_interval);
            ui.label(title(t, "Pi · ChatGPT 订阅", 14.));
            if let Some((_, status)) = &self.connection_status {
                match status {
                    Ok(()) => {
                        ui.colored_label(t.ok, "已在 Pi 中授权");
                    }
                    Err(message) => {
                        ui.colored_label(t.fg2, "等待 Pi 授权")
                            .on_hover_text(message);
                    }
                }
            }
            ui.horizontal_wrapped(|ui| {
                if button(ui, "在 Pi 中登录 ChatGPT…", Kind::Primary).clicked() {
                    if let Err(e) = runner::login(Route::PiChatGpt) {
                        self.connection_status =
                            Some((std::time::Instant::now(), Err(e.to_string())));
                        self.status = format!("{e:#}");
                    }
                }
                if button(ui, "刷新状态", Kind::Secondary).clicked() {
                    self.connection_status = None;
                    ui.ctx().request_repaint();
                }
            });
        });
    }
}

/// A theme choice drawn with that theme's own shell, well and groove colors.
fn theme_card(ui: &mut Ui, candidate: &Theme, selected: bool) -> egui::Response {
    let t = theme(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(138., 78.), Sense::click());
    let p = ui.painter();
    p.rect(
        rect,
        5,
        t.shell,
        Stroke::new(1.0f32, if selected { t.accent } else { t.groove }),
        egui::StrokeKind::Inside,
    );
    let mini = Rect::from_min_size(rect.min + vec2(6., 6.), vec2(rect.width() - 12., 46.));
    let left = mini.width() * 0.3;
    let right = mini.width() * 0.18;
    p.rect_filled(mini, 3, candidate.shell);
    let well = Rect::from_min_max(
        pos2(mini.left() + left, mini.top()),
        pos2(mini.right() - right, mini.bottom()),
    );
    p.rect_filled(well, 0, candidate.well);
    p.rect_filled(
        Rect::from_min_size(well.min, vec2(1., well.height())),
        0,
        candidate.groove,
    );
    p.rect_stroke(
        mini,
        3,
        Stroke::new(1.0f32, candidate.groove),
        egui::StrokeKind::Inside,
    );
    let radio = pos2(rect.left() + 12., rect.bottom() - 13.);
    p.circle_stroke(
        radio,
        6.,
        Stroke::new(1.0f32, if selected { t.accent } else { t.wire }),
    );
    if selected {
        p.circle_filled(radio, 3., t.accent);
    }
    p.text(
        radio + vec2(12., 0.),
        Align2::LEFT_CENTER,
        candidate.name,
        FontId::proportional(12.),
        if selected { t.strong } else { t.fg },
    );
    response
}
