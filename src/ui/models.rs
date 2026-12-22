use super::*;
use egui::Ui;
use weft::{
    auth::{self, Provider},
    effort,
};
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub(super) struct ModelLists(BTreeMap<Provider, List>);

enum List {
    Loading(Receiver<Result<Vec<String>>>),
    Loaded(Result<Vec<String>>),
}

impl List {
    fn start(ctx: &egui::Context, provider: Provider) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(auth::models(provider));
            ctx.request_repaint();
        });
        Self::Loading(rx)
    }

    fn poll(&mut self) {
        if let Self::Loading(rx) = self {
            match rx.try_recv() {
                Ok(result) => *self = Self::Loaded(result),
                Err(TryRecvError::Disconnected) => {
                    *self = Self::Loaded(Err(anyhow::anyhow!("模型查询中断")))
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }
}

impl ModelLists {
    fn get(&mut self, ctx: &egui::Context, provider: Provider) -> &List {
        let list = self
            .0
            .entry(provider)
            .or_insert_with(|| List::start(ctx, provider));
        list.poll();
        list
    }

    /// Picks the model and, next to it, how hard it thinks, if the model lets
    /// that be chosen.
    pub(super) fn inline_editor(
        &mut self,
        ui: &mut Ui,
        executor: &str,
        model: &mut String,
        level: &mut String,
    ) {
        ui.horizontal_wrapped(|ui| {
            let height = ui.spacing().interact_size.y;
            // Room for the short level name, the model taking the rest.
            let level_width = 92.;
            let model_width = (ui.available_width() - level_width - ui.spacing().item_spacing.x)
                .clamp(200., 250.);
            let before = model.clone();
            ui.allocate_ui(vec2(model_width, height), |ui| self.model_picker(ui, model));
            // A model with a single level leaves nothing to choose.
            if let [only] = effort::levels(executor, model)
                && *model != before
            {
                *level = (*only).to_owned();
            }
            if effort::levels(executor, model) != [level.as_str()] {
                ui.allocate_ui(vec2(level_width, height), |ui| {
                    effort_picker(ui, executor, model, level);
                });
                effort_warning(ui, executor, model, level);
            }
        });
    }

    /// One list of every subscription's models, under its name.
    fn model_picker(&mut self, ui: &mut Ui, model: &mut String) {
        let label = match model.split_once('/') {
            Some((_, "")) => "选择模型",
            Some((_, name)) if provider_of(model).is_some() => name,
            _ => model,
        }
        .to_owned();
        let popup = ui.make_persistent_id("model");
        model_popup(ui, popup, &label, |ui, height| {
            let mut retry = None;
            choices(ui, height, |ui| {
                for provider in Provider::ALL {
                    ui.weak(provider.name());
                    match self.get(ui.ctx(), provider) {
                        List::Loading(_) => {
                            ui.spinner();
                        }
                        List::Loaded(Err(error)) => {
                            ui.colored_label(theme(ui.ctx()).fail, error.to_string());
                            if button(ui, "重试", ButtonKind::Secondary).clicked() {
                                retry = Some(provider);
                            }
                        }
                        List::Loaded(Ok(ids)) => {
                            for id in ids {
                                let full = format!("{}/{id}", provider.model_prefix());
                                if ui.selectable_value(model, full, id).clicked() {
                                    ui.memory_mut(|mem| mem.close_popup());
                                }
                            }
                        }
                    }
                }
            });
            if let Some(provider) = retry {
                self.0.insert(provider, List::start(ui.ctx(), provider));
            }
        });
    }
}

fn provider_of(model: &str) -> Option<Provider> {
    Provider::from_model_prefix(model.split_once('/')?.0)
}

/// A saved level the model does not take stays as it is until the user picks
/// another one.
fn effort_picker(ui: &mut Ui, executor: &str, model: &str, level: &mut String) {
    let name = effort::label(level);
    let caption = format!("强度 · {}", name.split('（').next().unwrap_or_default());
    egui::ComboBox::from_id_salt("effort")
        .width(ui.available_width())
        .icon(caret)
        .selected_text(caption)
        .show_ui(ui, |ui| {
            for &option in effort::levels(executor, model) {
                if ui
                    .selectable_label(level == option, effort::label(option))
                    .clicked()
                {
                    *level = option.to_owned();
                }
            }
        });
}

fn effort_warning(ui: &mut Ui, executor: &str, model: &str, level: &str) {
    if !effort::levels(executor, model).contains(&level) {
        ui.colored_label(
            theme(ui.ctx()).fail,
            format!("此模型不支持强度 {level}，请改选"),
        );
    }
}

// Give the list its own scroll area and a fixed header. A ComboBox's built-in
// scroll area otherwise caps the list at the size of the first loading frame.
fn model_popup(ui: &mut Ui, id: egui::Id, label: &str, contents: impl FnOnce(&mut Ui, f32)) {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), ui.spacing().interact_size.y),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, ui.is_enabled(), label)
    });
    if response.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    let open = ui.memory(|m| m.is_popup_open(id));
    let visuals = if open {
        &ui.visuals().widgets.open
    } else {
        ui.style().interact(&response)
    };
    let screen = ui.ctx().screen_rect();
    let above = rect.top() - screen.top();
    let below = screen.bottom() - rect.bottom();
    let side = if above > below {
        egui::AboveOrBelow::Above
    } else {
        egui::AboveOrBelow::Below
    };
    let height = (above.max(below) - 24.).max(120.);
    ui.painter().rect(
        rect.expand(visuals.expansion),
        visuals.corner_radius,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(ui.spacing().button_padding);
    let icon = Rect::from_center_size(inner.right_center() - vec2(7., 0.), vec2(14., 14.));
    caret(ui, icon, visuals, open, side);
    line(
        ui.painter(),
        inner.left_center(),
        label,
        egui::TextStyle::Button.resolve(ui.style()),
        visuals.text_color(),
        inner.width() - 20.,
    );
    egui::popup::popup_above_or_below_widget(
        ui,
        id,
        &response,
        side,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            ui.set_max_height(height);
            contents(ui, height);
        },
    );
}

fn choices(
    ui: &mut Ui,
    height: f32,
    contents: impl FnOnce(&mut Ui),
) -> egui::scroll_area::ScrollAreaOutput<()> {
    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
    egui::ScrollArea::vertical()
        .id_salt("model_choices")
        .max_height(height)
        .show(ui, contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists all three providers' models as loaded.
    fn catalog(lists: &mut ModelLists) {
        for (provider, ids) in [
            (Provider::Claude, ["claude-opus-5-5", "claude-sonnet-5-5"]),
            (Provider::Gpt, ["gpt-6.2-sol", "gpt-6.3-astra"]),
            (Provider::Gemini, ["gemini-4-neon", "gemini-4-carbon"]),
        ] {
            let loaded = List::Loaded(Ok(ids.map(String::from).to_vec()));
            lists.0.insert(provider, loaded);
        }
    }

    #[test]
    fn one_list_holds_every_subscription_and_keeps_a_saved_id() {
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut lists = ModelLists::default();
        catalog(&mut lists);
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for saved in ["anthropic/claude-opus-5-5", "gpt/previous"] {
                let mut model = saved.to_owned();
                let mut labels = Vec::new();
                for _ in 0..3 {
                    labels = texts(ctx.run(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(820., 760.))),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                ui.set_width(230.);
                                let id = ui.make_persistent_id("model");
                                ui.memory_mut(|mem| mem.open_popup(id));
                                lists.model_picker(ui, &mut model);
                            });
                        },
                    ));
                }
                assert_eq!(model, saved);
                for shown in ["Claude", "claude-sonnet-5-5", "GPT", "gpt-6.3-astra", "Gemini"] {
                    assert!(labels.iter().any(|s| s == shown), "{shown} {labels:?}");
                }
            }
        }
    }

    #[test]
    fn last_model_is_reachable_in_a_short_list_viewport() {
        let ctx = egui::Context::default();
        let ids = (0..18).map(|i| format!("model-{i}")).collect::<Vec<_>>();
        let mut name = ids[0].clone();
        let mut last_visible = false;
        for _ in 0..3 {
            let frame = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut list = choices(ui, 110., |ui| {
                        for id in &ids {
                            ui.selectable_value(&mut name, id.clone(), id);
                        }
                    });
                    list.state.offset.y = list.content_size.y - list.inner_rect.height();
                    list.state.store(ctx, list.id);
                });
            });
            last_visible = frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text() == "model-17" && s.clip_rect.contains(t.visual_bounding_rect().center())));
        }
        assert!(last_visible);
    }

    fn texts(out: egui::FullOutput) -> Vec<String> {
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn effort_choices_follow_the_model_and_keep_an_unsupported_one() {
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for (model, saved, shown, hidden) in [
                (
                    "anthropic/claude-opus-5-5",
                    "medium",
                    "超高（xhigh）",
                    "不设置（off）",
                ),
                (
                    "anthropic/claude-sonnet-4-6",
                    "medium",
                    "最高（max）",
                    "超高（xhigh）",
                ),
                (
                    "openai-codex/gpt-6.2-sol",
                    "medium",
                    "超高（xhigh）",
                    "极低（minimal）",
                ),
                (
                    "google/gemini-4-carbon",
                    "medium",
                    "高（high）",
                    "超高（xhigh）",
                ),
                (
                    "openai-codex/gpt-6.2-sol",
                    "off",
                    "此模型不支持强度 off",
                    "极低（minimal）",
                ),
            ] {
                let mut level = saved.to_owned();
                let mut labels = Vec::new();
                for _ in 0..3 {
                    labels = texts(ctx.run(Default::default(), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            ui.set_width(230.);
                            let id = ui.make_persistent_id(egui::Id::new("effort"));
                            ui.memory_mut(|mem| mem.open_popup(id.with("popup")));
                            effort_picker(ui, "auto", model, &mut level);
                            effort_warning(ui, "auto", model, &level);
                        });
                    }));
                }
                assert_eq!(level, saved, "{model}");
                assert!(
                    labels.iter().any(|s| s.contains(shown)),
                    "{model} {labels:?}"
                );
                assert!(
                    !labels.iter().any(|s| s.ends_with(hidden)),
                    "{model} {labels:?}"
                );
            }
        }
    }

    #[test]
    fn a_model_that_takes_no_level_shows_no_box_for_it() {
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut lists = ModelLists::default();
        for (model, level) in [
            ("anthropic/claude-haiku-4-5", "off"),
            ("google/gemini-4-neon-high", "high"),
        ] {
            let (mut model, mut level) = (model.to_owned(), level.to_owned());
            let labels = texts(ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    lists.inline_editor(ui, "auto", &mut model, &mut level);
                });
            }));
            assert!(!labels.iter().any(|s| s.contains("强度")), "{model} {labels:?}");
        }
    }

    #[test]
    fn chat_node_new_workflow_and_trial_each_offer_the_effort() -> Result<()> {
        let root = tempfile::tempdir()?;
        weft::sys::git(root.path(), &["init"])?;
        let model = "openai-codex/gpt-6.2-sol";
        let workflow =
            weft::flow::Workflow::create_blank(root.path(), "demo", model, "high")?;
        let case = root.path().join("cases/sample");
        std::fs::create_dir_all(case.join("product"))?;
        std::fs::write(case.join("body.md"), "正文")?;
        std::fs::write(
            case.join("case.json"),
            serde_json::to_vec(&serde_json::json!({
                "format": 1, "name": "样例",
                "source": {"run":1,"step":1,"node":"step1","attempt":1,"before_tree":"t"},
                "node": {"id":"step1","title":"步骤一","kind":"agent"},
                "agent": {"executor":"auto","model":model,"effort":"max"},
                "baseline": {"status":"通过","reason":"","outputs":{}},
                "expect": null
            }))?,
        )?;
        let ctx = egui::Context::default();
        let mut app = App::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Some(root.path().into()),
        );
        let mut frame = eframe::Frame::_new_kittest();
        let mut render = |app: &mut App, expected: &str| {
            let mut labels = Vec::new();
            for _ in 0..4 {
                labels = texts(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180., 1200.))),
                        ..Default::default()
                    },
                    |ctx| eframe::App::update(app, ctx, &mut frame),
                ));
            }
            assert!(labels.iter().any(|l| l == expected), "缺少 {expected} {labels:?}");
        };
        for palette in THEMES {
            apply_theme(&ctx, palette);
            app.new_chat();
            render(&mut app, "强度 · 中");
            app.load_workflow(workflow.clone(), None)?;
            app.choose_node("step1", false)?;
            app.page = panel::Detail::Definition;
            render(&mut app, "强度 · 高");
            app.editors.new_workflow = Some(roles::NewWorkflowDialog {
                name: String::new(),
                model: model.into(),
                effort: "low".into(),
            });
            render(&mut app, "强度 · 低");
            app.editors.new_workflow = None;
            app.open_trial_panel(Some(case.clone()));
            render(&mut app, "强度 · 最高");
            app.trial.open = false;
        }
        Ok(())
    }

    #[test]
    fn a_model_and_effort_picked_on_a_node_are_its_own_and_can_be_taken_back() -> Result<()> {
        use super::super::canvas::tests::{at, window};
        use egui::{Key, Modifiers};

        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        catalog(&mut app.model_lists);
        let card = at(&app, "plan");
        ui.click(&mut app, card);
        app.layout.max = true;
        ui.size = vec2(1180., 2400.);
        ui.settle(&mut app);
        let own = || {
            let w = weft::flow::Workflow::load(&dir).unwrap();
            let node = w.node("plan").unwrap();
            let agent = w.agent(node).unwrap();
            (node.has_agent(), agent.model.clone(), agent.effort.clone())
        };
        let before = own();
        assert!(!before.0);
        pick(&mut ui, &mut app, "claude-opus-5-5");
        pick(&mut ui, &mut app, "claude-sonnet-5-5");
        assert_eq!(own().1, "anthropic/claude-sonnet-5-5", "{}", app.status);
        assert!(own().0);
        pick(&mut ui, &mut app, "强度 · 中");
        pick(&mut ui, &mut app, "高（high）");
        assert_eq!(own().2, "high", "{}", app.status);
        for _ in 0..2 {
            ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        }
        assert_eq!(own(), before, "{}", app.status);
        Ok(())
    }

    /// Clicks a text in the node panel, to the right of the canvas; the chat
    /// box has its own model list.
    #[track_caller]
    fn pick(ui: &mut super::super::probe::Probe, app: &mut App, shown: &str) {
        let right = app.canvas.viewport().right();
        let spot = ui.find(|text, at| text == shown && at.x > right);
        ui.click(app, spot);
    }

    #[test]
    fn a_service_tier_survives_the_form_copying_and_undo() -> Result<()> {
        use super::super::canvas::tests::{at, window};
        use super::super::edit::tests::menu;
        use anyhow::Context as _;
        use egui::{Key, Modifiers};

        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let disk = || weft::flow::Workflow::load(&dir).unwrap();
        let agent = |id: &str| {
            let w = disk();
            let agent = w.agent(w.node(id).unwrap()).unwrap();
            (agent.model.clone(), agent.service_tier.clone())
        };
        let sol = ("openai-codex/gpt-6.2-sol".to_owned(), "fast".to_owned());
        let mut set = disk();
        set.edit_node("plan", None, Some(&sol.0), None)?;
        set.set_service_tier("plan", "fast")?;
        set.save(&dir)?;
        app.rescan()?;
        ui.settle(&mut app);
        catalog(&mut app.model_lists);

        let card = at(&app, "plan");
        menu(&mut ui, &mut app, card, "复制");
        let copy = disk()
            .nodes
            .iter()
            .map(|n| n.id.clone())
            .find(|id| id.starts_with("plan") && id != "plan");
        assert_eq!(agent(&copy.context("副本")?), sol, "{}", app.status);
        ui.key(&mut app, Key::Z, Modifiers::COMMAND);

        app.canvas.fit();
        ui.settle(&mut app);
        let card = at(&app, "plan");
        ui.click(&mut app, card);
        app.layout.max = true;
        ui.size = vec2(1180., 2400.);
        ui.settle(&mut app);
        pick(&mut ui, &mut app, "gpt-6.2-sol");
        pick(&mut ui, &mut app, "gpt-6.3-astra");
        let astra = ("openai-codex/gpt-6.3-astra".to_owned(), "fast".to_owned());
        assert_eq!(agent("plan"), astra, "{}", app.status);

        // A model Codex does not run goes back to following.
        pick(&mut ui, &mut app, "gpt-6.3-astra");
        pick(&mut ui, &mut app, "claude-opus-5-5");
        let (model, tier) = agent("plan");
        assert!(model.starts_with("anthropic/"), "{model} {:?}", ui.labels());
        assert_eq!(tier, "follow");
        assert!(!std::fs::read_to_string(dir.join("workflow.json"))?.contains("service_tier"));

        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(agent("plan"), astra, "{}", app.status);
        ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(agent("plan"), sol, "{}", app.status);
        Ok(())
    }
}
