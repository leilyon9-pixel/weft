use super::*;
use egui::{Align2, Event, ImeEvent, Key, Ui, pos2};

/// What the user asked of a conversation's message box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ask {
    Send,
    /// Stop the reply being written.
    Stop,
}

pub(super) struct Composer {
    pub(super) height: f32,
    prompt: String,
    context: String,
    busy: bool,
    /// Takes the keyboard when next drawn.
    focus: bool,
    /// The text box, once drawn.
    input: Option<egui::Id>,
    /// An input method is still putting a word together.
    composing: bool,
}

impl Composer {
    pub(super) fn new(name: &str) -> Self {
        Self {
            height: 112.,
            prompt: String::new(),
            context: format!("{}  ·  新运行", name),
            busy: false,
            focus: false,
            input: None,
            composing: false,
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
    /// An input method is using the keyboard.
    pub(super) fn composing(&self) -> bool {
        self.composing
    }
    /// The keyboard is in this box.
    pub(super) fn typing(&self, ctx: &egui::Context) -> bool {
        self.input.is_some_and(|id| ctx.memory(|m| m.has_focus(id)))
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
                        send = self.composer_body(ui, None, None, false).is_some();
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
    /// be sent with. While a reply is being written the button stops it.
    pub(super) fn chat(
        &mut self,
        ui: &mut Ui,
        replying: bool,
        about: Option<&str>,
        choices: &mut dyn FnMut(&mut Ui) -> bool,
    ) -> Option<Ask> {
        self.busy = replying;
        self.composer_body(ui, Some(choices), about, replying)
    }
    pub(super) fn draft(&mut self, text: String) {
        self.prompt = text;
    }

    /// Takes the Enter that sends. Shift+Enter is left to the text box, and so
    /// is the Enter that picks a word in an input method.
    fn enter(&mut self, ui: &Ui, focused: bool) -> bool {
        let mut composing = self.composing;
        let mut picking = self.composing;
        ui.input(|i| {
            for event in &i.events {
                match event {
                    Event::Ime(ImeEvent::Preedit(text)) => {
                        composing = !text.is_empty();
                        picking |= composing;
                    }
                    Event::Ime(ImeEvent::Commit(_)) => {
                        composing = false;
                        picking = true;
                    }
                    Event::Ime(ImeEvent::Disabled) => composing = false,
                    _ => {}
                }
            }
        });
        self.composing = composing;
        if !focused {
            return false;
        }
        ui.input_mut(|i| {
            let mut pressed = false;
            i.events.retain(|event| {
                let plain = matches!(
                    event,
                    Event::Key { key: Key::Enter, pressed: true, modifiers, .. }
                        if modifiers.is_none()
                );
                pressed |= plain;
                !plain
            });
            pressed && !picking
        })
    }

    fn composer_body(
        &mut self,
        ui: &mut Ui,
        mut choices: Option<&mut dyn FnMut(&mut Ui) -> bool>,
        about: Option<&str>,
        replying: bool,
    ) -> Option<Ask> {
        let chat = choices.is_some();
        let id = ui.id().with(if chat { "message" } else { "requirement" });
        self.input = Some(id);
        let action = if chat { "发送" } else { "执行" };
        let t = theme(ui.ctx());
        if !chat {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.;
                ui.label(RichText::new(&self.context).size(12.).color(t.fg2));
            });
        }
        let mut ask = None;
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
                let focused = ui.memory(|m| m.has_focus(id));
                let entered = self.enter(ui, focused);
                if entered && !self.busy && !self.prompt.trim().is_empty() {
                    ask = Some(Ask::Send);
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
                        .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, Key::Enter))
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
                    if !chat {
                        ui.label(small(format!("{}  按节点配置执行", icon::ROBOT)))
                            .on_hover_text("在节点的「定义与产出」中切换订阅模型");
                    }
                    let ready = !self.busy && !self.prompt.trim().is_empty();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if replying {
                            if button(ui, &format!("{}  停止", icon::STOP), ButtonKind::Primary)
                                .on_hover_text("停止回复 · Esc")
                                .clicked()
                            {
                                ask = Some(Ask::Stop);
                            }
                            return;
                        }
                        let clicked = ui
                            .add_enabled_ui(ready, |ui| {
                                button(ui, &format!("{}  {action}", icon::ARROW_UP), ButtonKind::Primary)
                            })
                            .inner
                            .on_hover_text(format!("{action} · Enter，Shift+Enter 换行"))
                            .on_disabled_hover_text(if chat {
                                "输入消息后发送"
                            } else if self.busy {
                                "已有运行正在执行"
                            } else {
                                "输入需求后执行"
                            })
                            .clicked();
                        if clicked {
                            ask = Some(Ask::Send);
                        }
                    });
                });
            });
        ask
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Modifiers, Pos2, Rect, vec2};

    struct Box {
        ctx: egui::Context,
        composer: Composer,
        replying: bool,
    }

    impl Box {
        fn frame(&mut self, events: Vec<Event>) -> Option<Ask> {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600., 400.))),
                events,
                ..Default::default()
            };
            let mut ask = None;
            let _ = self.ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ask = self.composer.chat(ui, self.replying, None, &mut |_| true);
                });
            });
            ask
        }
    }

    fn enter(modifiers: Modifiers) -> Event {
        Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn enter_sends_shift_enter_breaks_the_line_and_an_input_method_keeps_its_enter() {
        let mut input = Box {
            ctx: egui::Context::default(),
            composer: Composer::new(""),
            replying: false,
        };
        install_fonts(&input.ctx, CODE_FONTS[0]);
        input.composer.focus();
        input.frame(vec![]);
        input.frame(vec![Event::Text("一".into())]);
        assert_eq!(input.frame(vec![enter(Modifiers::SHIFT)]), None);
        input.frame(vec![Event::Text("二".into())]);
        assert_eq!(input.composer.text(), "一\n二");

        // Picking a word: while it is being put together, and as it lands.
        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit(text.into()));
        assert_eq!(input.frame(vec![Event::Ime(ImeEvent::Enabled), preedit("san")]), None);
        assert_eq!(input.frame(vec![enter(Modifiers::NONE)]), None);
        let commit = Event::Ime(ImeEvent::Commit("三".into()));
        assert_eq!(input.frame(vec![enter(Modifiers::NONE), preedit(""), commit]), None);
        input.frame(vec![Event::Ime(ImeEvent::Disabled)]);
        assert_eq!(input.composer.text(), "一\n二三");

        assert_eq!(input.frame(vec![enter(Modifiers::NONE)]), Some(Ask::Send));
        assert_eq!(input.composer.text(), "一\n二三", "Enter 不该换行");

        // Nothing is sent while a reply is being written.
        input.replying = true;
        assert_eq!(input.frame(vec![enter(Modifiers::NONE)]), None);
    }
}
