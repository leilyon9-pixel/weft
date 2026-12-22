use super::*;

impl App {
    fn try_open_project(&mut self, path: PathBuf) {
        if let Err(error) = self.open(&path) {
            self.open_error = Some(error.to_string());
        }
    }

    pub(super) fn welcome(&mut self, ctx: &egui::Context) {
        let t = theme(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.shell).inner_margin(egui::Margin {
                left: 6,
                right: 6,
                top: 0,
                bottom: 6,
            }))
            .show(ctx, |ui| {
                let page = ui.max_rect();
                ui.painter().rect(
                    page,
                    8,
                    t.well,
                    Stroke::new(1.0f32, t.groove),
                    egui::StrokeKind::Inside,
                );
                let width = (page.width() - 72.).clamp(260., 580.);
                let left = page.center().x - width / 2.;
                let bounds = Rect::from_min_max(
                    Pos2::new(left, page.top() + 1.),
                    Pos2::new(left + width, page.bottom() - 1.),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(bounds), |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.set_min_width(width);
                        ui.add_space((page.height() * 0.28).max(32.));
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.;
                            ui.label(title(t, "打开工作区", 20.));
                            ui.label("选择一个本地 Git 工程");
                        });
                        ui.add_space(22.);
                        ui.horizontal(|ui| {
                            #[cfg(any(windows, target_os = "macos"))]
                            // The system dialog would take focus, so commands skip it.
                            if tag(ui, Some(icon::FOLDER), "选择文件夹").clicked()
                                && !super::view_control::automated(ui.ctx())
                            {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    self.try_open_project(dir);
                                }
                            }
                            if self.project.is_some() && tag(ui, None, "返回工作区").clicked()
                            {
                                self.open_error = None;
                                self.opening = false;
                            }
                        });
                        egui::Frame::new()
                            .fill(t.input)
                            .stroke(Stroke::new(1.0f32, t.groove))
                            .corner_radius(6)
                            .inner_margin(egui::Margin {
                                left: 10,
                                right: 10,
                                top: 10,
                                bottom: 6,
                            })
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                let field = ui.add(
                                    egui::TextEdit::singleline(&mut self.path)
                                        .frame(false)
                                        .desired_width(f32::INFINITY)
                                        .hint_text(RichText::new("粘贴文件夹路径").color(t.ph)),
                                );
                                let enter = field.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let ready = !self.path.trim().is_empty();
                                let open = ui
                                    .allocate_ui_with_layout(
                                        vec2(ui.available_width(), 28.),
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.add_enabled_ui(ready, |ui| {
                                                icon_button(ui, icon::ARROW_UP, "打开工程")
                                            })
                                            .inner
                                            .clicked()
                                        },
                                    )
                                    .inner;
                                if ready && (open || enter) {
                                    self.try_open_project(PathBuf::from(self.path.trim()));
                                }
                            });
                        if !self.recent.is_empty() {
                            ui.add_space(14.);
                            ui.label(title(t, "最近打开", 12.));
                            for path in self.recent.clone() {
                                let name = path.file_name().unwrap_or_default().to_string_lossy();
                                if row(ui, false, Lead::Icon(icon::CLOCK), &name, None, &[])
                                    .on_hover_text(path.display().to_string())
                                    .clicked()
                                {
                                    self.try_open_project(path.clone());
                                }
                            }
                        }
                        if let Some(error) = &self.open_error {
                            ui.add_space(2.);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.;
                                ui.label(
                                    RichText::new(icon::WARNING_CIRCLE).size(14.).color(t.fail),
                                );
                                ui.label(RichText::new(error).size(12.).color(t.fail));
                            });
                        }
                    });
                });
            });
    }
}
