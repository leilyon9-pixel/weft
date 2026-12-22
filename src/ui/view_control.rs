//! Carries out window commands. Pointer and keyboard input is injected into
//! egui: the real mouse, keyboard and window focus are never touched.

use super::chat::Current;
use super::panel::{Detail, PanelTab};
use super::snapshot::{self, Item};
use super::{App, egui};
use egui::{Event, Id, Key, Modifiers, PointerButton, Pos2, Vec2, vec2};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use weft::view_control::{Command, POLL_INTERVAL, Pending, ViewState};

/// How long the window must stay quiet after the last input before replying.
const SETTLE: Duration = Duration::from_millis(250);
const SETTLE_LIMIT: Duration = Duration::from_secs(2);
const RUN_LIMIT: Duration = Duration::from_secs(10);

const AUTOMATED: &str = "weft-automated";

/// Whether the frame is driven by a command, so that it must leave the real
/// pointer, keyboard and focus alone.
pub(super) fn automated(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(Id::new(AUTOMATED)))
        .unwrap_or(false)
}

pub(super) fn button_event(
    pos: Pos2,
    button: PointerButton,
    pressed: bool,
    modifiers: Modifiers,
) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    }
}

pub(super) fn key_event(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

/// One frame's worth of injected input.
#[derive(Default)]
struct Step {
    events: Vec<Event>,
    modifiers: Modifiers,
}

impl Step {
    fn of(event: Event) -> Self {
        Self {
            events: vec![event],
            modifiers: Modifiers::NONE,
        }
    }
}

struct Run {
    pending: Pending,
    /// `None` until the first frame has been drawn and the target found.
    steps: Option<VecDeque<Step>>,
    /// The user's own input, kept back so that it does not mix with ours.
    held: Vec<Event>,
    moved_pointer: bool,
    quiet_frames: u32,
    last_step: Instant,
    began: Instant,
}

#[derive(Default)]
pub(super) struct Automation {
    /// A test window, which never takes focus.
    pub(super) background: bool,
    run: Option<Run>,
    /// What the last `snapshot` numbered.
    refs: Vec<Item>,
    real_pointer: Option<Pos2>,
    replay: Vec<Event>,
    shot: Option<Result<(), String>>,
}

fn is_input(event: &Event) -> bool {
    !matches!(
        event,
        Event::WindowFocused(_) | Event::Screenshot { .. } | Event::AccessKitActionRequest(_)
    )
}

fn save_png(path: &Path, image: &egui::ColorImage) -> anyhow::Result<()> {
    let [width, height] = image.size;
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgb);
    let pixels: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(|p| [p.r(), p.g(), p.b()])
        .collect();
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(())
}

/// `Ctrl+J`, `Shift+Enter`, `Escape`.
fn chord(text: &str) -> Result<(Key, Modifiers), String> {
    let mut modifiers = Modifiers::NONE;
    let mut rest = text;
    while let Some((name, tail)) = rest.split_once('+').filter(|(_, tail)| !tail.is_empty()) {
        match name.to_ascii_lowercase().as_str() {
            "ctrl" | "cmd" => {
                modifiers.ctrl = true;
                modifiers.command = true;
            }
            "shift" => modifiers.shift = true,
            "alt" => modifiers.alt = true,
            _ => return Err(format!("不认识的修饰键 {name}")),
        }
        rest = tail;
    }
    let key = Key::from_name(rest)
        .or_else(|| Key::from_name(&rest.to_ascii_uppercase()))
        .ok_or_else(|| format!("不认识的按键 {rest}"))?;
    Ok((key, modifiers))
}

fn pair(text: &str) -> Option<Vec2> {
    let (x, y) = text.split_once(',')?;
    Some(vec2(x.trim().parse().ok()?, y.trim().parse().ok()?))
}

fn describe(item: &Item) -> String {
    let e = &item.element;
    format!(
        "#{} {} {:?} @{},{}",
        e.id, e.kind, e.text, e.rect[0], e.rect[1]
    )
}

impl Automation {
    /// The point a target names among what is on screen now.
    fn resolve(&mut self, target: &str, current: &mut Vec<Item>) -> Result<Pos2, String> {
        if let Some(at) = pair(target) {
            return Ok(at.to_pos2());
        }
        let found = if let Ok(id) = target.trim_start_matches('#').parse::<usize>() {
            let old = id
                .checked_sub(1)
                .and_then(|index| self.refs.get(index))
                .ok_or_else(|| format!("没有编号 {id}，请先运行 snapshot"))?;
            let same = |item: &&Item| {
                item.element.kind == old.element.kind && item.element.text == old.element.text
            };
            let distance = |item: &Item| item.rect.center().distance(old.rect.center());
            current
                .iter()
                .find(|item| same(item) && old.widget.is_some() && item.widget == old.widget)
                .or_else(|| {
                    current
                        .iter()
                        .filter(same)
                        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
                })
                .ok_or_else(|| format!("编号 {id} 已经不在画面上，请重新 snapshot"))?
        } else {
            let matching = |exact: bool| -> Vec<&Item> {
                current
                    .iter()
                    .filter(|item| {
                        [Some(&item.element.text), item.element.value.as_ref()]
                            .into_iter()
                            .flatten()
                            .any(|text| {
                                if exact {
                                    text == target
                                } else {
                                    text.contains(target)
                                }
                            })
                    })
                    .collect()
            };
            let mut found = matching(true);
            if found.is_empty() {
                found = matching(false);
            }
            match found[..] {
                [] => return Err(format!("画面上找不到 {target:?}")),
                [one] => one,
                _ => {
                    let list: Vec<_> = found.iter().map(|item| describe(item)).collect();
                    let message = format!(
                        "{target:?} 有多个，请按编号指定：\n{}",
                        list.join("\n")
                    );
                    self.refs = std::mem::take(current);
                    return Err(message);
                }
            }
        };
        if found.element.disabled {
            return Err(format!("{} 处于禁用状态", describe(found)));
        }
        Ok(found.rect.center())
    }

    /// The input that carries out a command, frame by frame.
    fn plan(&mut self, command: &Command, ctx: &egui::Context) -> Result<Vec<Step>, String> {
        let mut current = snapshot::collect(ctx);
        let hover = |at| [Step::of(Event::PointerMoved(at)), Step::default()];
        let press = |at, button, pressed| Step::of(button_event(at, button, pressed, Modifiers::NONE));
        let mut steps = Vec::new();
        match command {
            Command::Click {
                target,
                right,
                double,
            } => {
                let at = self.resolve(target, &mut current)?;
                let button = if *right {
                    PointerButton::Secondary
                } else {
                    PointerButton::Primary
                };
                steps.extend(hover(at));
                for _ in 0..if *double { 2 } else { 1 } {
                    steps.extend([press(at, button, true), press(at, button, false)]);
                }
            }
            Command::Drag { from, to } => {
                let start = self.resolve(from, &mut current)?;
                let end = match to.strip_prefix('+') {
                    Some(offset) => {
                        start + pair(offset).ok_or_else(|| format!("无法识别的位移 {to:?}"))?
                    }
                    None => self.resolve(to, &mut current)?,
                };
                let button = PointerButton::Primary;
                steps.extend(hover(start));
                steps.push(press(start, button, true));
                steps.extend(hover(start + (end - start) / 2.));
                steps.extend(hover(end));
                steps.push(press(end, button, false));
            }
            Command::Scroll { target, by } => {
                let at = self.resolve(target, &mut current)?;
                steps.extend(hover(at));
                steps.push(Step::of(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: -vec2(by[0], by[1]),
                    modifiers: Modifiers::NONE,
                }));
            }
            Command::Type(text) => {
                if !ctx.wants_keyboard_input() {
                    return Err("当前没有输入框获得焦点，请先点击输入框".into());
                }
                steps.push(Step::of(Event::Text(text.clone())));
            }
            Command::Key(text) => {
                let (key, modifiers) = chord(text)?;
                steps.extend([true, false].map(|pressed| Step {
                    events: vec![key_event(key, pressed, modifiers)],
                    modifiers,
                }));
            }
            Command::Screenshot(_) => {
                self.shot = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
            }
            Command::Inspect | Command::Focus(_) | Command::Fit | Command::Snapshot => {}
        }
        Ok(steps)
    }

    fn screenshot_path(&self) -> Option<PathBuf> {
        match &self.run.as_ref()?.pending.command {
            Command::Screenshot(path) => Some(path.clone()),
            _ => None,
        }
    }

    /// Called with each frame's input before egui sees it.
    pub(super) fn input(&mut self, raw: &mut egui::RawInput) {
        if let Some(path) = self.screenshot_path() {
            for event in &raw.events {
                if let Event::Screenshot { image, .. } = event {
                    self.shot = Some(save_png(&path, image).map_err(|e| format!("{e:#}")));
                }
            }
        }
        for event in &raw.events {
            match event {
                Event::PointerMoved(at) => self.real_pointer = Some(*at),
                Event::PointerGone => self.real_pointer = None,
                _ => {}
            }
        }
        match self.run.as_mut() {
            Some(run) if run.steps.is_some() => {
                let (mine, rest) = std::mem::take(&mut raw.events)
                    .into_iter()
                    .partition::<Vec<_>, _>(is_input);
                run.held.extend(mine);
                raw.events = rest;
                raw.focused = true;
                raw.modifiers = Modifiers::NONE;
                if let Some(step) = run.steps.as_mut().and_then(VecDeque::pop_front) {
                    run.moved_pointer |= step
                        .events
                        .iter()
                        .any(|e| matches!(e, Event::PointerMoved(_)));
                    raw.modifiers = step.modifiers;
                    raw.events.extend(step.events);
                    run.last_step = Instant::now();
                    run.quiet_frames = 0;
                }
            }
            _ => {
                self.replay.append(&mut raw.events);
                raw.events = std::mem::take(&mut self.replay);
            }
        }
    }
}

impl App {
    /// Picks up the next command before the frame is drawn.
    pub(super) fn receive_view_command(&mut self, ctx: &egui::Context) {
        let busy = self.automation.run.is_some();
        if let Some(server) = self.view_control.as_ref() {
            ctx.request_repaint_after(POLL_INTERVAL);
            if !busy && let Some(pending) = server.next() {
                match self.accept_view_command(&pending.command) {
                    Ok(()) => {
                        self.automation.run = Some(Run {
                            pending,
                            steps: None,
                            held: Vec::new(),
                            moved_pointer: false,
                            quiet_frames: 0,
                            last_step: Instant::now(),
                            began: Instant::now(),
                        });
                    }
                    Err(error) => pending.reply(Err(error)),
                }
            }
        }
        let automated = self.automation.background || self.automation.run.is_some();
        ctx.data_mut(|d| d.insert_temp(Id::new(AUTOMATED), automated));
    }

    fn accept_view_command(&mut self, command: &Command) -> Result<(), String> {
        match command {
            Command::Focus(_) | Command::Fit if self.opening => {
                return Err("当前窗口仍在选择工程，画布未打开".into());
            }
            Command::Focus(id) => {
                self.choose_node(id, true).map_err(|e| e.to_string())?;
                self.layout.show(PanelTab::Workflow);
            }
            Command::Fit => {
                self.layout.show(PanelTab::Workflow);
                self.canvas.fit();
            }
            _ => {}
        }
        Ok(())
    }

    /// Moves the running command on, once the frame has been drawn.
    pub(super) fn drive_view_command(&mut self, ctx: &egui::Context) {
        let Some(mut run) = self.automation.run.take() else {
            return;
        };
        let command = run.pending.command.clone();
        let result = match command {
            Command::Inspect | Command::Focus(_) | Command::Fit => Some(Ok(self.view_state())),
            Command::Snapshot => {
                let mut state = self.view_state();
                self.automation.refs = snapshot::collect(ctx);
                state.elements = self
                    .automation
                    .refs
                    .iter()
                    .map(|item| item.element.clone())
                    .collect();
                Some(Ok(state))
            }
            _ if run.steps.is_none() => {
                let busy = ctx.input(|i| i.pointer.any_down());
                let planned = if busy {
                    Err("窗口里正按着鼠标，稍后再试".into())
                } else {
                    self.automation.plan(&command, ctx)
                };
                match planned {
                    Ok(steps) => {
                        run.steps = Some(steps.into());
                        run.began = Instant::now();
                        None
                    }
                    Err(error) => Some(Err(error)),
                }
            }
            _ if run.began.elapsed() >= RUN_LIMIT => Some(Err("窗口没能完成命令".into())),
            Command::Screenshot(_) => self
                .automation
                .shot
                .take()
                .map(|saved| saved.map(|()| self.view_state())),
            _ => {
                let idle = run.steps.as_ref().is_some_and(VecDeque::is_empty);
                if idle {
                    run.quiet_frames += 1;
                }
                let waited = run.last_step.elapsed();
                let still = ctx.input(|i| i.smooth_scroll_delta == Vec2::ZERO);
                (idle
                    && (run.quiet_frames >= 3 && waited >= SETTLE && still
                        || waited >= SETTLE_LIMIT))
                    .then(|| Ok(self.view_state()))
            }
        };
        match result {
            Some(result) => {
                if run.moved_pointer
                    && let Some(at) = self.automation.real_pointer
                {
                    self.automation.replay.push(Event::PointerMoved(at));
                }
                self.automation.replay.append(&mut run.held);
                run.pending.reply(result);
            }
            None => self.automation.run = Some(run),
        }
        ctx.request_repaint();
    }

    fn view_state(&self) -> ViewState {
        if self.opening {
            return ViewState {
                page: "open".into(),
                ..Default::default()
            };
        }
        let mut state = self.canvas.view_state();
        state.status = self.status.clone();
        state.workflow = self.work.dir.clone();
        state.run_id = self.work.run_id;
        state.event_count = self.work.inspect.count;
        if let Some(Current::Saved(id)) = self.chat.current {
            state.conversation = Some(id);
        }
        let layout = &self.layout;
        state.panel = Some(
            match (layout.open, layout.max) {
                (false, _) => "closed",
                (true, false) => "docked",
                (true, true) => "max",
            }
            .into(),
        );
        if layout.open {
            state.tab = Some(
                match layout.tab {
                    PanelTab::Workflow if self.page == Detail::Process => "loop",
                    PanelTab::Workflow => "definition",
                    PanelTab::Runs => "runs",
                    PanelTab::Roles => "roles",
                }
                .into(),
            );
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::super::probe::Probe;
    use super::*;
    use anyhow::Result;
    use std::sync::Arc;
    use weft::view_control::{self, Element};

    /// Sends a command the way `weft-cli` does, drawing frames until the reply.
    /// `meanwhile` is what the user's own keyboard delivers during it.
    fn send_while(
        app: &mut App,
        ui: &mut Probe,
        project: &Path,
        command: Command,
        meanwhile: &str,
    ) -> Result<ViewState> {
        let shot = matches!(command, Command::Screenshot(_));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| view_control::request(project, command));
            let mut user = Some(meanwhile).filter(|text| !text.is_empty());
            while !worker.is_finished() {
                ui.settle(app);
                if app.automation.run.as_ref().is_some_and(|r| r.steps.is_some()) {
                    if let Some(text) = user.take() {
                        ui.type_text(app, text);
                    }
                }
                if shot {
                    ui.event(
                        app,
                        Event::Screenshot {
                            viewport_id: egui::ViewportId::ROOT,
                            user_data: Default::default(),
                            image: Arc::new(egui::ColorImage::new([4, 3], egui::Color32::RED)),
                        },
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            // Whatever was held back arrives now.
            ui.settle(app);
            worker.join().unwrap()
        })
    }

    fn click(target: &str) -> Command {
        Command::Click {
            target: target.into(),
            right: false,
            double: false,
        }
    }

    fn element<'a>(state: &'a ViewState, kind: &str, text: &str) -> &'a Element {
        state
            .elements
            .iter()
            .find(|e| e.kind == kind && e.text.contains(text))
            .unwrap_or_else(|| panic!("{kind} {text}: {:#?}", state.elements))
    }

    #[test]
    fn commands_drive_the_window_without_the_real_pointer() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let project = repo.path();
        weft::sys::git(project, &["init"])?;
        let flow = project.join("workflows/a");
        std::fs::create_dir_all(flow.join("nodes"))?;
        std::fs::write(
            flow.join("workflow.json"),
            r#"{"name":"甲","format":1,"commands":{"v":["git","--version"]},"nodes":[
            {"id":"check","kind":"command","title":"检查","run":["v"]}]}"#,
        )?;
        std::fs::write(flow.join("nodes/check.md"), "检查版本")?;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(project.into()));
        let app = &mut app;
        let ui = &mut Probe::new(&ctx);
        ui.settle(app);
        let send =
            |app: &mut App, ui: &mut Probe, command| send_while(app, ui, project, command, "");

        let state = send(app, ui, Command::Snapshot)?;
        element(&state, "button", "检查");
        element(&state, "button", "+ 节点");
        let tab = element(&state, "button", "运行记录").id;
        let state = send(app, ui, click(&tab.to_string()))?;
        assert_eq!(state.tab.as_deref(), Some("runs"));
        send(app, ui, click("工作流"))?;

        let error = send(app, ui, click("没有这个")).unwrap_err().to_string();
        assert!(error.contains("找不到"), "{error}");
        let error = send(app, ui, Command::Type("x".into())).unwrap_err().to_string();
        assert!(error.contains("没有输入框"), "{error}");

        send(app, ui, click("甲"))?;
        send(app, ui, click("新建空白工作流"))?;
        let state = send(app, ui, Command::Snapshot)?;
        let field = element(&state, "textbox", "").id;
        send(app, ui, click(&field.to_string()))?;
        send(app, ui, Command::Type("乙x".into()))?;
        send(app, ui, Command::Key("Backspace".into()))?;
        send_while(app, ui, project, Command::Type("丙".into()), "丁")?;
        assert_eq!(
            app.editors.new_workflow.as_ref().unwrap().name,
            "乙丙丁"
        );
        send(app, ui, click("取消"))?;
        assert!(app.editors.new_workflow.is_none());

        let before = send(app, ui, Command::Inspect)?;
        let state = send(app, ui, Command::Snapshot)?;
        let card = element(&state, "button", "检查").rect;
        send(
            app,
            ui,
            Command::Drag {
                from: "检查 ·".into(),
                to: "+-60,40".into(),
            },
        )?;
        assert!(flow.join("layout.json").is_file(), "{card:?}");

        let scrolled = send(
            app,
            ui,
            Command::Scroll {
                target: format!("{},{}", card[0] - 100, card[1] + 150),
                by: [0., 120.],
            },
        )?;
        assert!(
            scrolled.pan != before.pan || scrolled.zoom != before.zoom,
            "{scrolled:?}"
        );

        let file = project.join("shot.png");
        send(app, ui, Command::Screenshot(file.clone()))?;
        let bytes = std::fs::read(file)?;
        assert_eq!(&bytes[1..4], b"PNG");
        assert_eq!(&bytes[16..24], [0, 0, 0, 4, 0, 0, 0, 3]);
        Ok(())
    }

    #[test]
    fn chords_name_keys_and_modifiers() {
        let (key, modifiers) = chord("Ctrl+j").unwrap();
        assert_eq!(key, Key::J);
        assert!(modifiers.command && !modifiers.shift);
        assert_eq!(chord("Shift+Enter").unwrap().0, Key::Enter);
        assert_eq!(chord("+").unwrap().0, Key::Plus);
        assert!(chord("Hyper+J").is_err());
        assert!(chord("nothing").is_err());
    }
}
