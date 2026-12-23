use super::*;
use egui::{Align2, FontId, Sense, Ui, pos2};

use weft::auth::{self, AuthStatus, Connection, Provider};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(super) struct Connections {
    rows: Vec<Connection>,
    pending: Option<Receiver<(Vec<Connection>, Option<String>)>>,
    signing_in: Option<Provider>,
    error: Option<String>,
}

impl Connections {
    fn start(&mut self, ctx: &egui::Context, login: Option<Provider>) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.signing_in = login;
        self.error = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match login {
                None => (auth::status_all(), None),
                Some(provider) => match auth::launch_login(provider) {
                    Ok(row) => (vec![row], None),
                    Err(e) => {
                        let row = Connection::new(provider, auth::check(provider));
                        (vec![row], Some(e.to_string()))
                    }
                },
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    /// Whether `provider` was found signed in when last checked.
    pub(super) fn ready(&self, provider: Provider) -> bool {
        self.rows
            .iter()
            .any(|row| row.provider == provider && matches!(row.state, AuthStatus::Ready(_)))
    }

    /// The way back in for a turn that failed for want of a sign-in.
    pub(super) fn sign_in(&mut self, ui: &mut Ui, provider: Provider) {
        let t = theme(ui.ctx());
        if self.signing_in == Some(provider) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("登录中，请在打开的窗口或浏览器里完成");
            });
            return;
        }
        let caption = format!("登录 {}", provider.name());
        let idle = self.pending.is_none();
        if ui
            .add_enabled_ui(idle, |ui| button(ui, &caption, ButtonKind::Primary))
            .inner
            .clicked()
        {
            self.start(ui.ctx(), Some(provider));
        }
        if let Some(error) = &self.error {
            ui.colored_label(t.fail, error);
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Ok((rows, error)) => {
                for row in rows {
                    self.rows.retain(|old| old.provider != row.provider);
                    self.rows.push(row);
                }
                self.error = error;
            }
            Err(TryRecvError::Disconnected) => self.error = Some("认证检查已中断".into()),
            Err(TryRecvError::Empty) => return false,
        }
        self.pending = None;
        self.signing_in = None;
        true
    }

    fn menu(&mut self, ui: &mut Ui) {
        let t = theme(ui.ctx());
        if self.rows.is_empty() && self.error.is_none() {
            self.start(ui.ctx(), None);
        }
        let idle = self.pending.is_none();
        let mut login = None;
        ui.set_width(312.);
        ui.horizontal(|ui| {
            ui.label(title(t, "订阅连接", 14.));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled_ui(idle, |ui| button(ui, "刷新", ButtonKind::Ghost))
                    .inner
                    .clicked()
                {
                    self.start(ui.ctx(), None);
                }
                if !idle {
                    ui.add(egui::Spinner::new().size(12.).color(t.accent));
                }
            });
        });
        for p in Provider::ALL {
            let state = self
                .rows
                .iter()
                .find(|row| row.provider == p)
                .map(|row| &row.state);
            let (label, color) = if self.signing_in == Some(p) {
                ("登录中", t.run)
            } else {
                match state {
                    Some(s @ AuthStatus::Ready(_)) => (s.label(), t.ok),
                    Some(s @ AuthStatus::NotLoggedIn) => (s.label(), t.fg3),
                    Some(s) => (s.label(), t.fail),
                    None => ("检查中", t.fg3),
                }
            };
            ui.separator();
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(12., 16.), Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, color);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    ui.label(title(t, p.name(), 13.));
                    ui.label(
                        RichText::new(format!("{} · {label}", p.mode()))
                            .size(12.)
                            .color(t.fg2),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = matches!(state, Some(AuthStatus::Ready(_)));
                    let caption = if ready { "重新登录" } else { "登录" };
                    let kind = if ready {
                        ButtonKind::Secondary
                    } else {
                        ButtonKind::Primary
                    };
                    if ui
                        .add_enabled_ui(idle, |ui| button(ui, caption, kind))
                        .inner
                        .clicked()
                    {
                        login = Some(p);
                    }
                });
            });
            if let Some(AuthStatus::Error(reason)) = state {
                ui.colored_label(t.fail, reason);
            }
        }
        if login.is_some() {
            self.start(ui.ctx(), login);
        }
        if let Some(error) = &self.error {
            ui.colored_label(t.fail, error);
        }
    }
}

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
                        && icon_button(ui, icon::SIDEBAR_SIMPLE, "切换工程导航 · Ctrl+B").clicked()
                    {
                        self.toggle_sidebar();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        #[cfg(windows)]
                        chrome::controls(ui);
                        ui.add_space(2.);
                        if workspace
                            && icon_button_with(
                                ui,
                                icon::SIDEBAR_SIMPLE,
                                "工作流面板 · Ctrl+J",
                                28.,
                                true,
                            )
                            .clicked()
                        {
                            self.layout.open = !self.layout.open;
                        }
                        self.settings_menu(ui);
                        self.connections_menu(ui);
                        #[cfg(windows)]
                        chrome::drag_region(ui);
                    });
                });
                if workspace {
                    self.workspace_switcher(ui, bar);
                }
            });
    }

    /// Project and conversation in the middle of the title bar; clicking
    /// switches project.
    fn workspace_switcher(&mut self, ui: &mut Ui, bar: Rect) {
        let project = self.project.as_deref();
        let rect = Rect::from_center_size(
            bar.center(),
            vec2((bar.width() - 560.).clamp(160., 440.), 24.),
        );
        let name = project
            .and_then(Path::file_name)
            .map_or("打开工程".into(), |name| name.to_string_lossy());
        let conversation = self.chat.current_name();
        let label = format!("{name}  /  {conversation}");
        let path = project.map_or(String::new(), |p| format!("{}\n", p.display()));
        let response = dropdown(ui, rect, "workspace_switcher", icon::FOLDER, &label)
            .on_hover_text(format!("{path}切换工程"));
        let popup = ui.id().with("switch_workspace");
        if response.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let mut pick = None;
        egui::popup_below_widget(
            ui,
            popup,
            &response,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_width(rect.width().max(260.) - 16.);
                egui::ScrollArea::vertical()
                    .max_height(420.)
                    // A popup keeps the size it first had; without this a
                    // scroll area in it stays at egui's 64 point minimum.
                    .min_scrolled_height(420.)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        if row(
                            ui,
                            false,
                            Lead::Icon(icon::FOLDER),
                            "打开其他工程",
                            None,
                            &[],
                        )
                        .clicked()
                        {
                            self.opening = true;
                            ui.memory_mut(|m| m.close_popup());
                        }
                        for path in &self.recent {
                            let name = path.file_name().unwrap_or_default().to_string_lossy();
                            let current = self.project.as_ref() == Some(path);
                            if row(ui, current, Lead::Icon(icon::FOLDER), &name, None, &[])
                                .on_hover_text(path.display().to_string())
                                .clicked()
                            {
                                pick = Some(path.clone());
                                ui.memory_mut(|m| m.close_popup());
                            }
                        }
                    });
            },
        );
        if let Some(path) = pick {
            let result = self.open(&path);
            self.report(result);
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
            self.connections.menu(ui);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_gpt_login_replaces_only_the_pending_row() {
        let (tx, rx) = mpsc::channel();
        let mut menu = Connections {
            rows: Provider::ALL
                .into_iter()
                .map(|provider| Connection::new(provider, AuthStatus::NotLoggedIn))
                .collect(),
            pending: Some(rx),
            signing_in: Some(Provider::Gpt),
            ..Default::default()
        };
        tx.send((
            vec![Connection::new(
                Provider::Gpt,
                AuthStatus::Ready(auth::AccountSummary {
                    mode: Provider::Gpt.mode(),
                    runtime: "openai-codex",
                }),
            )],
            None,
        ))
        .unwrap();
        menu.poll();
        assert!(menu.pending.is_none() && menu.signing_in.is_none());
        assert_eq!(menu.rows.len(), 3);
        for row in menu.rows {
            assert_eq!(
                matches!(row.state, AuthStatus::Ready(_)),
                row.provider == Provider::Gpt
            );
        }
    }

    #[test]
    fn login_result_updates_the_connections_menu_in_both_themes() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let (tx, rx) = mpsc::channel();
        let mut menu = Connections {
            pending: Some(rx),
            signing_in: Some(Provider::Gemini),
            ..Default::default()
        };
        let rows = Provider::ALL
            .into_iter()
            .map(|provider| {
                Connection::new(
                    provider,
                    if provider == Provider::Gemini {
                        AuthStatus::Ready(auth::AccountSummary {
                            mode: provider.mode(),
                            runtime: "Antigravity CLI",
                        })
                    } else {
                        AuthStatus::NotLoggedIn
                    },
                )
            })
            .collect();
        tx.send((rows, None)).unwrap();
        menu.poll();
        assert!(menu.pending.is_none() && menu.signing_in.is_none());
        for palette in THEMES {
            apply_theme(&ctx, palette);
            let frame = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| menu.menu(ui));
            });
            for label in [
                "Claude",
                "GPT",
                "Gemini",
                "Google OAuth · 已连接",
                "刷新",
                "重新登录",
            ] {
                assert!(
                    frame.shapes.iter().any(|item| matches!(&item.shape,
                    egui::Shape::Text(text) if text.galley.text() == label)),
                    "未绘制 {label}"
                );
            }
        }
    }
}
