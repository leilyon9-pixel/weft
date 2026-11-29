use super::*;
use egui::{Align2, Ui, pos2};

impl App {
    /// The node a new turn would start from: the pinned parent, otherwise the
    /// selected leaf task or completed turn.
    pub(super) fn composer_target(&self) -> Option<Node> {
        if let Some(pinned) = self.node(self.pinned_parent) {
            return Some(pinned.clone());
        }
        let n = self.node(self.selected)?;
        let leaf = n.kind == "Task"
            && !self
                .nodes
                .iter()
                .any(|c| c.parent == Some(n.id) && c.kind == "Task");
        (leaf || (n.kind == "Turn" && n.status == "已完成")).then(|| n.clone())
    }

    /// Floats at the bottom center of the canvas, above the graph layer.
    pub(super) fn composer(&mut self, ctx: &egui::Context, canvas: Rect) {
        let Some(n) = self.composer_target() else {
            return;
        };
        let width = DOCK_WIDTH.min(canvas.width() - 32.).max(180.);
        let response = egui::Area::new(egui::Id::new("composer"))
            .order(egui::Order::Middle)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(canvas.center().x, canvas.bottom() - 12.))
            .constrain_to(canvas)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 3.;
                egui::ScrollArea::vertical()
                    .max_height(canvas.height() * 0.60)
                    .show(ui, |ui| {
                        let r = self.composer_body(ui, &n, canvas.height());
                        self.report(r);
                    });
            });
        let height = response.response.rect.height();
        if (self.composer_height - height).abs() > 1. {
            self.composer_height = height;
            ctx.request_repaint();
        }
    }

    fn composer_body(&mut self, ui: &mut Ui, n: &Node, canvas_height: f32) -> Result<()> {
        let t = theme(ui.ctx());
        let mut unpinned = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let label = format!(
                "起点 #{} · {}",
                n.id,
                short(
                    first_line(&n.title),
                    ((ui.available_width() - 135.) / 12.).max(4.) as usize
                )
            );
            ui.label(RichText::new(label).size(12.).color(t.fg2))
                .on_hover_text(&n.title);
            if self.pinned_parent.is_some() {
                if tag(ui, Some(icon::PUSH_PIN), "取消固定起点").clicked() {
                    self.pinned_parent = None;
                    unpinned = true;
                }
            } else if n.kind == "Turn"
                && tag(ui, Some(icon::PUSH_PIN), "固定起点")
                    .on_hover_text("继续从此节点派生")
                    .clicked()
            {
                self.pinned_parent = Some(n.id);
            }
        });
        if unpinned {
            return Ok(());
        }
        let mut send = false;
        egui::Frame::new()
            .fill(t.input)
            .stroke(Stroke::new(1.0f32, t.groove))
            .corner_radius(6)
            .inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 7,
                bottom: 4,
            })
            .show(ui, |ui| -> Result<()> {
                ui.set_width(ui.available_width());
                ui.spacing_mut().text_edit_width = ui.available_width();
                ui.spacing_mut().item_spacing.y = 4.;
                let pi = matches!(self.route, Route::Pi | Route::PiChatGpt);
                if self.route == Route::Pi || self.route.is_external() || self.pi_tool.is_some() {
                    egui::ScrollArea::vertical()
                        .max_height(canvas_height * 0.45)
                        .show(ui, |ui| self.route_fields(ui))
                        .inner?;
                }
                if !self.route.is_external() {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.prompt)
                            .id(egui::Id::new("turn_prompt"))
                            .frame(false)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text(RichText::new("想改什么？怎样算完成？").color(t.ph)),
                    );
                }
                ui.horizontal_wrapped(|ui| -> Result<()> {
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                    ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
                    let small = |text: String| RichText::new(text).size(12.).color(t.fg);
                    egui::ComboBox::from_id_salt("route")
                        .icon(caret)
                        .selected_text(small(format!("{}  {}", icon::ROBOT, self.route.name())))
                        .width(if ui.available_width() < 380. {
                            140.
                        } else {
                            180.
                        })
                        .truncate()
                        .show_ui(ui, |ui| {
                            for r in Route::selectable() {
                                ui.selectable_value(&mut self.route, r, r.name());
                            }
                        });
                    if pi {
                        let (rule, _) = ui.allocate_exact_size(vec2(9., 12.), egui::Sense::hover());
                        ui.painter().vline(
                            rule.center().x,
                            rule.y_range(),
                            Stroke::new(1.0f32, t.wire),
                        );
                        egui::ComboBox::from_id_salt("turn_pi_tool")
                            .icon(caret)
                            .selected_text(small(format!(
                                "{}  {}",
                                icon::WRENCH,
                                self.pi_tool.map_or("无工具", Route::name)
                            )))
                            .width(90.)
                            .truncate()
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.pi_tool, None, "无");
                                for tool in Route::selectable().filter(|r| r.is_external()) {
                                    ui.selectable_value(&mut self.pi_tool, Some(tool), tool.name());
                                }
                            })
                            .response
                            .on_hover_text("授权 Pi 调用一次工具（可选）");
                    }
                    if !self.route.is_external()
                        && self.route != Route::Pi
                        && self.pi_tool.is_none()
                    {
                        ui.menu_button(icon::GEAR_SIX, |ui| {
                            ui.set_max_width(280.);
                            let r = self.route_fields(ui);
                            self.report(r);
                        })
                        .response
                        .on_hover_text("执行设置与登录");
                    }
                    let ready = self.job.is_none()
                        && (!self.prompt.trim().is_empty()
                            || self.route == Route::RustTests
                            || self.route.is_external());
                    let heading = if n.kind == "Turn" {
                        "派生新一轮"
                    } else {
                        "发起一轮"
                    };
                    let action = if self.route == Route::Gemini {
                        "信任本轮工作副本并执行"
                    } else {
                        "创建并执行"
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        send = ui
                            .add_enabled_ui(ready, |ui| {
                                button(ui, &format!("{}  执行", icon::ARROW_UP), Kind::Primary)
                            })
                            .inner
                            .on_hover_text(format!("{heading} · {action} · Ctrl+Enter"))
                            .on_disabled_hover_text(if self.job.is_some() {
                                "等待当前执行结束"
                            } else {
                                "输入任务后执行"
                            })
                            .clicked();
                    });
                    Ok(())
                })
                .inner?;
                let ready = self.job.is_none()
                    && (!self.prompt.trim().is_empty()
                        || self.route == Route::RustTests
                        || self.route.is_external());
                if ready
                    && ui.input_mut(|i| {
                        i.consume_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND,
                            egui::Key::Enter,
                        ))
                    })
                {
                    send = true;
                }
                Ok(())
            })
            .inner?;
        if send {
            self.begin(n)?;
        }
        Ok(())
    }

    /// Settings that only some execution routes need, shown above the prompt.
    /// The sign-in link ends the route note.
    fn route_fields(&mut self, ui: &mut Ui) -> Result<()> {
        let t = theme(ui.ctx());
        let note = |text: String| RichText::new(text).size(12.).color(t.fg2);
        if self.route == Route::Pi {
            ui.label("Provider / model");
            ui.text_edit_singleline(&mut self.model);
            ui.label(note("额度由该 provider 的登录或 API 配置决定。".into()));
        }
        let mut login = false;
        if self.route == Route::PiChatGpt || login_label(self.route).is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                if self.route == Route::PiChatGpt {
                    ui.label(note(format!(
                        "{} · Pi 执行工具，分支历史保存在本机。",
                        runner::GPT_MODEL
                    )));
                }
                if let Some(label) = login_label(self.route) {
                    login = ui
                        .link(RichText::new(label).size(12.).color(t.fg))
                        .clicked();
                }
            });
        }
        if login {
            runner::login(self.route)?;
        }
        if self.route.is_external() {
            self.tools.draw(ui, self.route);
        } else if let Some(tool) = self.pi_tool {
            self.tools.draw(ui, tool);
        }
        Ok(())
    }
}

/// Routes whose official sign-in can be opened from the composer.
fn login_label(route: Route) -> Option<&'static str> {
    match route {
        Route::PiChatGpt => Some("在 Pi 中登录 ChatGPT…"),
        Route::Antigravity | Route::Claude => Some("打开官方登录…"),
        _ => None,
    }
}
