use super::*;
use egui::Ui;
use weft::{
    auth::{self, Provider},
    effort,
    flow::DEFAULT_MODEL,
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

    /// Picks the model and, next to it, how hard it thinks.
    pub(super) fn editor(
        &mut self,
        ui: &mut Ui,
        executor: &str,
        model: &mut String,
        level: &mut String,
    ) {
        self.model_picker(ui, model);
        if let Some(provider) = provider_of(model) {
            ui.weak(auth::capabilities(provider).summary());
        }
        effort_picker(ui, executor, model, level, false);
        effort_warning(ui, executor, model, level);
    }

    /// The same choices side by side, for the message box.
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
            ui.allocate_ui(vec2(model_width, height), |ui| {
                ui.horizontal(|ui| self.model_picker(ui, model));
            })
            .response
            .on_hover_text(
                provider_of(model).map_or(String::new(), |p| auth::capabilities(p).summary().into()),
            );
            ui.allocate_ui(vec2(level_width, height), |ui| {
                effort_picker(ui, executor, model, level, true);
            });
            effort_warning(ui, executor, model, level);
        });
    }

    fn model_picker(&mut self, ui: &mut Ui, model: &mut String) {
        let (prefix, _) = model.split_once('/').unwrap_or(("", ""));
        let original = Provider::from_model_prefix(prefix);
        let mut selected = original;
        // Side by side the provider is as narrow as its names; stacked, both fill.
        let width = if ui.layout().is_horizontal() {
            84.
        } else {
            ui.available_width()
        };
        egui::ComboBox::from_id_salt("provider")
            .width(width)
            .icon(caret)
            .selected_text(match original {
                Some(p) => p.name(),
                None => prefix,
            })
            .show_ui(ui, |ui| {
                for provider in Provider::ALL {
                    ui.selectable_value(&mut selected, Some(provider), provider.name());
                }
            });
        let Some(provider) = selected else {
            ui.weak(model.as_str());
            return;
        };
        if selected != original {
            *model = format!("{}/", provider.model_prefix());
        }
        let (prefix, current) = model.split_once('/').unwrap();
        // Never replace an existing workflow's ID, even when the catalog changes.
        let mut name = current.to_owned();
        let mut caption = "选择模型";
        if name.is_empty() {
            match self.get(ui.ctx(), provider) {
                List::Loading(_) => caption = "正在加载模型…",
                List::Loaded(Err(_)) => caption = "加载失败，点击重试",
                List::Loaded(Ok(ids)) => {
                    let preferred = match provider {
                        Provider::Claude => {
                            DEFAULT_MODEL.split_once('/').map_or(DEFAULT_MODEL, |(_, id)| id)
                        }
                        Provider::Gpt => "gpt-6.2-sol",
                        Provider::Gemini => "gemini-4-neon",
                    };
                    if ids.iter().any(|id| id == preferred) {
                        name = preferred.into();
                    }
                }
            }
        }
        let mut retry = false;
        let label = if name.is_empty() {
            caption.to_owned()
        } else {
            name.clone()
        };
        let popup = ui.make_persistent_id(("model", provider.model_prefix()));
        model_popup(ui, popup, &label, |ui, height| {
            match self.get(ui.ctx(), provider) {
                List::Loading(_) => {
                    ui.spinner();
                    ui.weak("正在加载模型…");
                }
                List::Loaded(Err(error)) => {
                    ui.colored_label(theme(ui.ctx()).fail, error.to_string());
                    retry = button(ui, "重试", ButtonKind::Secondary).clicked();
                }
                List::Loaded(Ok(ids)) => {
                    if !name.is_empty() && !ids.contains(&name) {
                        ui.weak(format!("当前模型 · {name}"));
                    }
                    let list_height = height - 36.;
                    let rows_height = ids.len() as f32
                        * (ui.spacing().interact_size.y + ui.spacing().item_spacing.y);
                    ui.horizontal(|ui| {
                        let hint = if rows_height > list_height {
                            " · 滚动查看更多"
                        } else {
                            ""
                        };
                        ui.weak(format!("共 {} 个模型{hint}", ids.len()));
                        retry = button(ui, "刷新", ButtonKind::Ghost).clicked();
                    });
                    choices(ui, ids, &mut name, list_height);
                }
            }
        });
        if retry {
            self.0.insert(provider, List::start(ui.ctx(), provider));
        }
        if name != current {
            *model = format!("{prefix}/{name}");
        }
    }
}

fn provider_of(model: &str) -> Option<Provider> {
    Provider::from_model_prefix(model.split_once('/')?.0)
}

/// A saved level the model does not take stays as it is until the user picks
/// another one. `short` leaves the full name to the hover text.
fn effort_picker(ui: &mut Ui, executor: &str, model: &str, level: &mut String, short: bool) {
    if model.ends_with('/') {
        return;
    }
    let levels = effort::levels(executor, model);
    let full = format!("推理强度 · {}", effort::label(level));
    let caption = if short {
        let name = effort::label(level);
        format!("强度 · {}", name.split('（').next().unwrap_or_default())
    } else {
        full.clone()
    };
    if levels.contains(&level.as_str()) && levels.len() == 1 {
        let fixed = if level == "off" {
            "推理强度 · 此模型不支持调节".to_owned()
        } else {
            format!("{full} · 由模型 ID 固定")
        };
        if short {
            ui.weak(caption).on_hover_text(fixed);
        } else {
            ui.weak(fixed);
        }
        return;
    }
    let response = egui::ComboBox::from_id_salt("effort")
        .width(ui.available_width())
        .icon(caret)
        .selected_text(caption)
        .show_ui(ui, |ui| {
            for &option in levels {
                if ui
                    .selectable_label(level == option, effort::label(option))
                    .clicked()
                {
                    *level = option.to_owned();
                }
            }
        })
        .response;
    if short {
        response.on_hover_text(full);
    }
}

fn effort_warning(ui: &mut Ui, executor: &str, model: &str, level: &str) {
    if !model.ends_with('/') && !effort::levels(executor, model).contains(&level) {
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
    ids: &[String],
    name: &mut String,
    height: f32,
) -> egui::scroll_area::ScrollAreaOutput<()> {
    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
    egui::ScrollArea::vertical()
        .id_salt("model_choices")
        .max_height(height)
        .show(ui, |ui| {
            for id in ids {
                if ui.selectable_value(name, id.clone(), id).clicked() {
                    ui.memory_mut(|mem| mem.close_popup());
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_catalog_fits_a_desktop_and_small_windows_indicate_overflow() {
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut lists = ModelLists::default();
        let ids = (0..18)
            .map(|i| format!("claude-test-{i:02}"))
            .collect::<Vec<_>>();
        lists
            .0
            .insert(Provider::Claude, List::Loaded(Ok(ids.clone())));
        let mut model = "anthropic/claude-test-00".to_owned();
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for height in [760., 520.] {
                let mut visible = Vec::new();
                for _ in 0..6 {
                    let out = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(820., height))),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                ui.set_width(230.);
                                ui.add_space(height - 208.);
                                let id = ui.make_persistent_id(("model", "anthropic"));
                                ui.memory_mut(|mem| mem.open_popup(id));
                                lists.editor(ui, "auto", &mut model, &mut "medium".into());
                            });
                        },
                    );
                    visible = out
                        .shapes
                        .into_iter()
                        .filter_map(|s| {
                            if let egui::Shape::Text(t) = s.shape
                                && s.clip_rect.contains(t.visual_bounding_rect().center())
                            {
                                return Some(t.galley.text().to_owned());
                            }
                            None
                        })
                        .collect();
                }
                if height > 600. {
                    assert!(ids.iter().all(|id| visible.contains(id)), "{visible:?}");
                } else {
                    assert!(
                        visible.iter().any(|s| s.contains("滚动查看更多")),
                        "{visible:?}"
                    );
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
                    let mut list = choices(ui, &ids, &mut name, 110.);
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
                    "anthropic/claude-haiku-4-5",
                    "off",
                    "此模型不支持调节",
                    "低（low）",
                ),
                (
                    "google/gemini-4-neon-high",
                    "high",
                    "由模型 ID 固定",
                    "低（low）",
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
                            effort_picker(ui, "auto", model, &mut level, false);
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
            render(&mut app, "推理强度 · 高（high）");
            app.editors.new_workflow = Some(roles::NewWorkflowDialog {
                name: String::new(),
                model: model.into(),
                effort: "low".into(),
            });
            render(&mut app, "推理强度 · 低（low）");
            app.editors.new_workflow = None;
            app.open_trial_panel(Some(case.clone()));
            render(&mut app, "推理强度 · 最高（max）");
            app.trial.open = false;
        }
        Ok(())
    }

    #[test]
    fn model_dropdown_follows_provider_and_preserves_saved_ids() {
        let ctx = egui::Context::default();
        install_fonts(&ctx, CODE_FONTS[0]);
        let mut lists = ModelLists::default();
        for (provider, ids) in [
            (Provider::Claude, ["claude-opus-5-6", "claude-sonnet-5-5"]),
            (Provider::Gpt, ["gpt-6.2-sol", "gpt-6.3-astra"]),
            (Provider::Gemini, ["gemini-4-neon", "gemini-4-carbon"]),
        ] {
            lists
                .0
                .insert(provider, List::Loaded(Ok(ids.map(String::from).to_vec())));
        }
        for palette in THEMES {
            apply_theme(&ctx, palette);
            for (provider, saved, expected, other) in [
                (
                    Provider::Claude,
                    "anthropic/",
                    DEFAULT_MODEL,
                    "claude-sonnet-5-5",
                ),
                (
                    Provider::Gpt,
                    "openai-codex/",
                    "openai-codex/gpt-6.2-sol",
                    "gpt-6.3-astra",
                ),
                (
                    Provider::Gemini,
                    "google/",
                    "google/gemini-4-neon",
                    "gemini-4-carbon",
                ),
                (
                    Provider::Gpt,
                    "gpt/previous",
                    "gpt/previous",
                    "gpt-6.3-astra",
                ),
            ] {
                let mut model = saved.to_owned();
                let mut labels = Vec::new();
                for _ in 0..3 {
                    let out = ctx.run(Default::default(), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            ui.set_width(230.);
                            let id = ui.make_persistent_id(("model", provider.model_prefix()));
                            ui.memory_mut(|mem| mem.open_popup(id));
                            lists.editor(ui, "auto", &mut model, &mut "medium".into());
                        });
                    });
                    labels = out
                        .shapes
                        .into_iter()
                        .filter_map(|s| match s.shape {
                            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                }
                assert_eq!(model, expected);
                assert!(labels.iter().any(|s| s == other), "{labels:?}");
                assert_eq!(
                    labels.iter().any(|s| s == "gpt-6.3-astra"),
                    provider == Provider::Gpt
                );
            }
        }
    }

    #[test]
    fn the_form_saves_a_picked_model_and_effort_and_takes_them_back() -> Result<()> {
        use super::super::canvas::tests::{at, window};
        use egui::{Key, Modifiers};

        let (_repo, dir, _ctx, mut app, mut ui) = window()?;
        let ids = ["claude-opus-5-5", "claude-sonnet-5-5"].map(String::from);
        let loaded = List::Loaded(Ok(ids.to_vec()));
        app.model_lists.0.insert(Provider::Claude, loaded);
        let card = at(&app, "plan");
        ui.click(&mut app, card);
        app.layout.max = true;
        ui.size = vec2(1180., 2400.);
        ui.settle(&mut app);
        let agent = || {
            let w = weft::flow::Workflow::load(&dir).unwrap();
            let node = w.node("plan").unwrap();
            let agent = w.agent(node).unwrap();
            (agent.model.clone(), agent.effort.clone())
        };
        let before = agent();
        // The form is to the right of the canvas; the chat box has its own.
        let pick = |ui: &mut super::super::probe::Probe, app: &mut App, shown: &str| {
            let right = app.canvas.viewport().right();
            let spot = ui.find(|text, at| text == shown && at.x > right);
            ui.click(app, spot);
        };
        pick(&mut ui, &mut app, "claude-opus-5-5");
        pick(&mut ui, &mut app, "claude-sonnet-5-5");
        assert_eq!(agent().0, "anthropic/claude-sonnet-5-5", "{}", app.status);
        pick(&mut ui, &mut app, "推理强度 · 中（medium）");
        pick(&mut ui, &mut app, "高（high）");
        assert_eq!(agent().1, "high", "{}", app.status);
        for _ in 0..2 {
            ui.key(&mut app, Key::Z, Modifiers::COMMAND);
        }
        assert_eq!(agent(), before, "{}", app.status);
        Ok(())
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
        for (provider, ids) in [
            (Provider::Gpt, ["gpt-6.2-sol", "gpt-6.3-astra"]),
            (Provider::Claude, ["claude-opus-5-5", "claude-sonnet-5-5"]),
        ] {
            let loaded = List::Loaded(Ok(ids.map(String::from).to_vec()));
            app.model_lists.0.insert(provider, loaded);
        }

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
        let pick = |ui: &mut super::super::probe::Probe, app: &mut App, shown: &str| {
            let right = app.canvas.viewport().right();
            let spot = ui.find(|text, at| text == shown && at.x > right);
            ui.click(app, spot);
        };
        pick(&mut ui, &mut app, "gpt-6.2-sol");
        pick(&mut ui, &mut app, "gpt-6.3-astra");
        let astra = ("openai-codex/gpt-6.3-astra".to_owned(), "fast".to_owned());
        assert_eq!(agent("plan"), astra, "{}", app.status);

        // A model Codex does not run goes back to following.
        pick(&mut ui, &mut app, "GPT");
        pick(&mut ui, &mut app, "Claude");
        pick(&mut ui, &mut app, "选择模型");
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
