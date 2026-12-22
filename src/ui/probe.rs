//! Drives the whole window in tests, with pointer and keyboard events injected
//! into egui rather than the real mouse.

use super::*;
use eframe::App as _;
use egui::{Event, Key, Modifiers, PointerButton};

pub(super) struct Probe {
    ctx: egui::Context,
    frame: eframe::Frame,
    pub(super) size: egui::Vec2,
    /// What the last frame wrote, and where.
    texts: Vec<(String, Rect)>,
}

impl Probe {
    pub(super) fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            frame: eframe::Frame::_new_kittest(),
            size: vec2(1180., 760.),
            texts: Vec::new(),
        }
    }

    fn input(&self, events: Vec<Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            ..Default::default()
        }
    }

    fn run(&mut self, app: &mut App, events: Vec<Event>) {
        let input = self.input(events);
        self.frame(app, input);
    }

    fn frame(&mut self, app: &mut App, input: egui::RawInput) {
        let out = self.ctx.run(input, |ctx| app.update(ctx, &mut self.frame));
        self.texts = out
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.galley.rect.translate(t.pos.to_vec2()),
                )),
                _ => None,
            })
            .collect();
    }

    /// Asks the window to close.
    pub(super) fn close(&mut self, app: &mut App) {
        let mut input = self.input(Vec::new());
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        self.frame(app, input);
    }

    /// Frames enough for a change to reach the screen.
    pub(super) fn settle(&mut self, app: &mut App) {
        for _ in 0..3 {
            self.run(app, Vec::new());
        }
    }

    pub(super) fn labels(&self) -> Vec<&str> {
        self.texts.iter().map(|(text, _)| text.as_str()).collect()
    }

    pub(super) fn shows(&self, part: &str) -> bool {
        self.texts.iter().any(|(text, _)| text.contains(part))
    }

    /// The middle of the first text that `wanted` accepts.
    #[track_caller]
    pub(super) fn find(&self, wanted: impl Fn(&str, Pos2) -> bool) -> Pos2 {
        self.texts
            .iter()
            .find(|(text, rect)| wanted(text, rect.center()))
            .map(|(_, rect)| rect.center())
            .unwrap_or_else(|| panic!("找不到要点的文字 {:?}", self.labels()))
    }

    pub(super) fn hover(&mut self, app: &mut App, pos: Pos2) {
        self.run(app, vec![Event::PointerMoved(pos)]);
        self.settle(app);
    }

    pub(super) fn click(&mut self, app: &mut App, pos: Pos2) {
        self.press(app, pos, PointerButton::Primary);
    }

    pub(super) fn right_click(&mut self, app: &mut App, pos: Pos2) {
        self.press(app, pos, PointerButton::Secondary);
    }

    fn press(&mut self, app: &mut App, pos: Pos2, button: PointerButton) {
        self.hover(app, pos);
        self.button(app, pos, button, true);
        self.button(app, pos, button, false);
        self.settle(app);
    }

    fn button(&mut self, app: &mut App, pos: Pos2, button: PointerButton, pressed: bool) {
        self.run(
            app,
            vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }],
        );
    }

    /// Takes hold at `from` and, still holding, moves to `to`.
    pub(super) fn drag(&mut self, app: &mut App, from: Pos2, to: Pos2) {
        self.hover(app, from);
        self.button(app, from, PointerButton::Primary, true);
        self.hover(app, to);
    }

    pub(super) fn release(&mut self, app: &mut App, at: Pos2) {
        self.button(app, at, PointerButton::Primary, false);
        self.settle(app);
    }

    pub(super) fn key(&mut self, app: &mut App, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.run(
                app,
                vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }],
            );
        }
        self.settle(app);
    }

    pub(super) fn type_text(&mut self, app: &mut App, text: &str) {
        self.run(app, vec![Event::Text(text.into())]);
        self.settle(app);
    }
}
