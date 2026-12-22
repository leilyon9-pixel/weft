use super::chat::Current;
use super::*;
use egui::{Align2, Sense, Ui, pos2};
use weft::flow::{Run, RunStatus, Scope, Wait};

/// One conversation as the list shows it.
struct Entry {
    id: i64,
    name: String,
    age: String,
    /// The node and run a node conversation is about.
    node: Option<String>,
    replying: bool,
}

enum Act {
    Open(PathBuf, i64),
    Rename(i64, String),
    Name(i64, String),
    Delete(i64, String),
}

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
        self.conversation_groups(ui);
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

    /// The recent projects, the open one first, each with its conversations.
    fn conversation_groups(&mut self, ui: &mut Ui) {
        let mut act = None;
        for project in self.recent.clone() {
            let name = project.file_name().unwrap_or_default().to_string_lossy();
            let open = !self.chat.folded.contains(&project);
            let header = group_header(ui, &name, Some(open))
                .on_hover_text(project.display().to_string());
            if header.clicked() && !self.chat.folded.remove(&project) {
                self.chat.folded.insert(project.clone());
            }
            if !open {
                continue;
            }
            let entries = self.entries(&project);
            if entries.is_empty() {
                ui.horizontal(|ui| {
                    ui.add_space(9.);
                    ui.weak("暂无对话");
                });
            }
            for entry in entries {
                if let Some(chosen) = self.conversation_row(ui, &project, entry) {
                    act = Some(chosen);
                }
            }
            ui.add_space(4.);
        }
        let result = match act {
            Some(Act::Open(project, id)) => self.switch_chat(&project, id),
            Some(Act::Rename(id, title)) => {
                self.chat.renaming = Some((id, title, true));
                Ok(())
            }
            Some(Act::Name(id, title)) => self.rename_chat(id, &title),
            Some(Act::Delete(id, title)) => {
                self.chat.deleting = Some((id, title));
                Ok(())
            }
            None => Ok(()),
        };
        self.report(result);
    }

    fn entries(&self, project: &Path) -> Vec<Entry> {
        // Conversations keep their project as an absolute path.
        let project = std::path::absolute(project).unwrap_or_else(|_| project.into());
        self.chat
            .listed
            .iter()
            .filter(|c| c.scope.project() == &project)
            .map(|c| Entry {
                id: c.id,
                name: self.chat.name_of(c.id, &c.title),
                age: age(c.age_seconds),
                node: match &c.scope {
                    Scope::Node {
                        node_id, run_id, ..
                    } => Some(match run_id {
                        Some(run) => format!("节点 {node_id} · #{run}"),
                        None => format!("节点 {node_id} · 工作流定义"),
                    }),
                    Scope::Architect { .. } => None,
                },
                replying: self.chat.replying(c.id),
            })
            .collect()
    }

    fn conversation_row(&mut self, ui: &mut Ui, project: &Path, entry: Entry) -> Option<Act> {
        let id = entry.id;
        if let Some((renaming, text, focus)) = &mut self.chat.renaming
            && *renaming == id
        {
            let response = ui.add_sized(
                vec2(ui.available_width(), 26.),
                egui::TextEdit::singleline(text).vertical_align(egui::Align::Center),
            );
            if std::mem::take(focus) {
                response.request_focus();
            } else if response.lost_focus() {
                // Enter keeps the new name; leaving any other way drops it.
                let entered = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let name = entered.then(|| Act::Name(id, text.clone()));
                self.chat.renaming = None;
                return name;
            }
            return None;
        }
        let selected = self.chat.current == Some(Current::Saved(id));
        let menu = ui.make_persistent_id(("conversation_menu", id));
        let next = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 26.));
        // The row under the pointer and the one on show trade their age for
        // the menu button.
        let active = selected
            || ui.rect_contains_pointer(next)
            || ui.memory(|m| m.is_popup_open(menu));
        let lead = if entry.replying {
            Lead::Busy
        } else if entry.node.is_some() {
            Lead::Icon(icon::CUBE)
        } else {
            Lead::Icon(icon::CHAT_CIRCLE)
        };
        let trailing = if active { "     " } else { &entry.age };
        let mut tip = entry.name.clone();
        if let Some(node) = &entry.node {
            tip = format!("{tip}\n{node}");
        }
        if entry.replying {
            tip.push_str("\n回复中");
        }
        let response = row(ui, selected, lead, &entry.name, Some(trailing), &[]);
        let response = response.on_hover_text(tip);
        let mut act = response
            .clicked()
            .then(|| Act::Open(project.into(), id));
        if !active {
            return act;
        }
        let at = Rect::from_center_size(
            pos2(response.rect.right() - 15., response.rect.center().y),
            vec2(22., 22.),
        );
        let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(at));
        let more = icon_button_with(&mut corner, icon::DOTS_THREE, "改名或删除", 22., false);
        if more.clicked() || response.secondary_clicked() {
            ui.memory_mut(|m| m.toggle_popup(menu));
            // The click that opens it would close it again this frame.
            ui.ctx().request_repaint();
            return act;
        }
        egui::popup_below_widget(
            ui,
            menu,
            &more,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_width(132.);
                if row(ui, false, Lead::Icon(icon::PENCIL_SIMPLE), "改名", None, &[]).clicked() {
                    act = Some(Act::Rename(id, entry.name.clone()));
                    ui.memory_mut(|m| m.close_popup());
                }
                if entry.replying {
                    ui.weak("回复中，不能删除");
                } else if row(ui, false, Lead::Icon(icon::TRASH), "删除", None, &[]).clicked() {
                    act = Some(Act::Delete(id, entry.name.clone()));
                    ui.memory_mut(|m| m.close_popup());
                }
            },
        );
        act
    }

    pub(super) fn delete_modal(&mut self, ctx: &egui::Context) {
        let Some((id, name)) = self.chat.deleting.clone() else {
            return;
        };
        let t = theme(ctx);
        let modal = egui::Modal::new(egui::Id::new("delete_conversation")).show(ctx, |ui| {
            ui.set_width(320.);
            ui.label(title(t, "删除对话", 14.));
            ui.add_space(4.);
            ui.label(format!("「{name}」将从列表移除，内容仍留在本机运行库。"));
            ui.add_space(8.);
            ui.horizontal(|ui| {
                let yes = button(ui, "删除", ButtonKind::Primary).clicked();
                let no = button(ui, "取消", ButtonKind::Ghost).clicked();
                (yes, no)
            })
            .inner
        });
        let (yes, no) = modal.inner;
        if yes {
            self.chat.deleting = None;
            let result = self.delete_chat(id);
            self.report(result);
        } else if no || modal.should_close() {
            self.chat.deleting = None;
        }
    }
}

fn age(seconds: u64) -> String {
    match seconds {
        0..60 => "刚刚".into(),
        60..3600 => format!("{}分", seconds / 60),
        3600..86400 => format!("{}时", seconds / 3600),
        _ => format!("{}天", seconds / 86400),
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

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;
    use fs2::FileExt;

    fn labels(app: &mut App, ctx: &egui::Context, size: egui::Vec2) -> Vec<String> {
        let mut frame = eframe::Frame::_new_kittest();
        let mut labels = Vec::new();
        for _ in 0..3 {
            let out = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ctx| app.update(ctx, &mut frame),
            );
            labels = out
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect();
        }
        labels
    }

    #[test]
    fn conversations_of_each_project_are_listed_switched_renamed_and_deleted() -> Result<()> {
        let repos = [tempfile::tempdir()?, tempfile::tempdir()?];
        for repo in &repos {
            sys::git(repo.path(), &["init"])?;
        }
        let [here, there] = [
            sys::git_root(repos[0].path())?,
            sys::git_root(repos[1].path())?,
        ];
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, Some(here.clone()));
        app.recent = vec![here.clone(), there.clone()];
        let db = app.db.as_ref().unwrap();
        let create = |project: &PathBuf, title: &str| {
            let scope = Scope::Architect {
                project: project.clone(),
            };
            db.create_conversation(&scope, title, None, None)
        };
        let first = create(&here, "第一个对话")?.id;
        let second = create(&here, "第二个对话")?.id;
        let other = create(&there, "别处的对话")?.id;
        app.open_latest_chat();
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for size in [vec2(1180., 760.), vec2(820., 520.)] {
                let shown = labels(&mut app, &ctx, size);
                for name in ["第一个对话", "第二个对话", "别处的对话"] {
                    assert!(shown.iter().any(|l| l == name), "缺少 {name} {shown:?}");
                }
            }
        }
        let size = vec2(1180., 760.);

        app.switch_chat(&here, first)?;
        assert_eq!(app.chat.current, Some(Current::Saved(first)));
        app.layout.max = true;
        app.switch_chat(&there, other)?;
        assert!(!app.layout.max);
        assert_eq!(app.project.as_ref(), Some(&there));
        assert_eq!(app.chat.current, Some(Current::Saved(other)));

        app.switch_chat(&here, second)?;
        app.rename_chat(second, "改过的名字")?;
        assert_eq!(app.chat.current_name(), "改过的名字");
        assert!(labels(&mut app, &ctx, size).iter().any(|l| l == "改过的名字"));

        // Another process holds the turn: it shows, and blocks deletion.
        let lock = app._isolated.path().join(format!("chats/{second}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap())?;
        let held = std::fs::File::create(lock)?;
        held.lock_exclusive()?;
        app.chat.listed.clear();
        app.work.version = None;
        app.db.as_ref().unwrap().rename_conversation(first, "第一个")?;
        app.rename_chat(second, "改过的名字")?;
        assert!(labels(&mut app, &ctx, size).iter().any(|l| l == "正在回复…"));
        assert!(app.delete_chat(second).is_err());
        drop(held);

        app.chat.deleting = Some((second, "改过的名字".into()));
        let shown = labels(&mut app, &ctx, size);
        assert!(
            shown
                .iter()
                .any(|l| l.contains("从列表移除，内容仍留在本机运行库")),
            "{shown:?}"
        );
        app.chat.deleting = None;
        app.delete_chat(second)?;
        assert_eq!(app.chat.current, Some(Current::Saved(first)));
        assert!(!labels(&mut app, &ctx, size).iter().any(|l| l == "改过的名字"));
        Ok(())
    }
}
