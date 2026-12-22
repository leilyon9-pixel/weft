use super::*;
use egui::{Align2, Ui, pos2};

pub(super) struct Composer {
    pub(super) height: f32,
    prompt: String,
    context: String,
    busy: bool,
    /// Takes the keyboard when next drawn.
    focus: bool,
}

impl Composer {
    pub(super) fn new(name: &str) -> Self {
        Self {
            height: 112.,
            prompt: String::new(),
            context: format!("{}  ·  新运行", name),
            busy: false,
            focus: false,
        }
    }
    pub(super) fn focus(&mut self) {
        self.focus = true;
    }
    pub(super) fn clear(&mut self) {
        self.prompt.clear();
    }
    pub(super) fn text(&self) -> String {
        self.prompt.trim().to_owned()
    }

    /// Floats at the bottom center of the canvas, above the graph layer.
    /// `blocked` says why a run cannot start now, if it cannot.
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        canvas: Rect,
        busy: bool,
        blocked: Option<&str>,
    ) -> bool {
        self.busy = busy || blocked.is_some();
        let mut send = false;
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
                        if let Some(reason) = blocked {
                            ui.colored_label(theme(ui.ctx()).run, reason);
                        }
                        send = self.composer_body(ui, None, None);
                    });
            });
        let height = response.response.rect.height();
        if (self.height - height).abs() > 1. {
            self.height = height;
            ctx.request_repaint();
        }
        send
    }

    /// The message box of a conversation, `about` a node when it has one.
    /// `choices` draws the model pickers inside it and returns whether they can
    /// be sent with.
    pub(super) fn chat(
        &mut self,
        ui: &mut Ui,
        busy: bool,
        about: Option<&str>,
        choices: &mut dyn FnMut(&mut Ui) -> bool,
    ) -> bool {
        self.busy = busy;
        self.composer_body(ui, Some(choices), about)
    }
    pub(super) fn draft(&mut self, text: String) {
        self.prompt = text;
    }

    fn composer_body(
        &mut self,
        ui: &mut Ui,
        mut choices: Option<&mut dyn FnMut(&mut Ui) -> bool>,
        about: Option<&str>,
    ) -> bool {
        let chat = choices.is_some();
        let id = ui.id().with(if chat { "message" } else { "requirement" });
        let action = if chat { "发送" } else { "执行" };
        let t = theme(ui.ctx());
        if !chat {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.;
                ui.label(RichText::new(&self.context).size(12.).color(t.fg2));
            });
        }
        let mut send = false;
        egui::Frame::new()
            .fill(t.input)
            .stroke(Stroke::new(1.0f32, about.map_or(t.groove, |_| t.accent)))
            .corner_radius(6)
            .inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 7,
                bottom: 4,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().text_edit_width = ui.available_width();
                ui.spacing_mut().item_spacing.y = 4.;
                let ready = !self.busy && !self.prompt.trim().is_empty();
                if ready
                    && ui.memory(|m| m.has_focus(id))
                    && ui.input_mut(|i| {
                        i.consume_shortcut(&egui::KeyboardShortcut::new(
                            egui::Modifiers::COMMAND,
                            egui::Key::Enter,
                        ))
                    })
                {
                    send = true;
                }
                let hint = match about {
                    Some(node) => format!("就「{node}」提问或描述想改的地方…"),
                    None if chat => "提问或描述想改的地方…".into(),
                    None => "想改什么？怎样算完成？".into(),
                };
                let input = ui.add(
                    egui::TextEdit::multiline(&mut self.prompt)
                        .id(id)
                        .frame(false)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(RichText::new(hint).color(t.ph)),
                );
                if std::mem::take(&mut self.focus) {
                    input.request_focus();
                }
                if let Some(choices) = &mut choices
                    && !choices(ui)
                {
                    self.busy = true;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                    ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
                    let small = |text: String| RichText::new(text).size(12.).color(t.fg);
                    if chat {
                        ui.label(small("Ctrl+Enter".into()));
                    } else {
                        ui.label(small(format!("{}  按节点配置执行", icon::ROBOT)))
                            .on_hover_text("在节点的「定义与产出」中切换订阅模型");
                    }
                    let ready = !self.busy && !self.prompt.trim().is_empty();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        send |= ui
                            .add_enabled_ui(ready, |ui| {
                                button(ui, &format!("{}  {action}", icon::ARROW_UP), ButtonKind::Primary)
                            })
                            .inner
                            .on_hover_text(format!("{action} · Ctrl+Enter"))
                            .on_disabled_hover_text(if chat {
                                "输入消息后发送"
                            } else if self.busy {
                                "已有运行正在执行"
                            } else {
                                "输入需求后执行"
                            })
                            .clicked();
                    });
                });
            });
        send
    }
}
