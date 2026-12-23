//! Pictures among a step's materials and outputs: small side by side, large on
//! a click, and all of them in one view to compare.

use super::*;
use anyhow::Context as _;
use egui::{Align2, Color32, Sense, TextureHandle, Ui, Vec2};
use std::collections::HashMap;
use weft::flow::picture_at;

/// The most a picture is decoded to for the screen. The file keeps its size.
const SCREEN_SIDE: usize = 4096;
const CAPTION: f32 = 18.;

pub(super) struct Shot {
    pub caption: String,
    pub path: PathBuf,
    /// Told on hover, where it is known.
    pub fingerprint: Option<String>,
}

#[derive(Default)]
pub(super) struct Gallery {
    /// By path, as a step writes a file once. Only what the last frame looked
    /// at is kept.
    seen: HashMap<PathBuf, Seen>,
    viewer: Option<Viewer>,
}

struct Seen {
    picture: bool,
    /// Decoded when first drawn.
    texture: Option<Result<TextureHandle, String>>,
    used: bool,
}

struct Viewer {
    shots: Vec<Shot>,
    /// The one shown alone, or all of them side by side.
    single: Option<usize>,
}

impl Gallery {
    fn seen(&mut self, path: &Path) -> &mut Seen {
        let seen = self
            .seen
            .entry(path.to_owned())
            .or_insert_with(|| Seen {
                picture: picture_at(path).is_some(),
                texture: None,
                used: true,
            });
        seen.used = true;
        seen
    }

    /// Reads a picture again, for one that has been written over.
    pub fn forget(&mut self, path: &Path) {
        self.seen.remove(path);
    }

    pub fn is_picture(&mut self, path: &Path) -> bool {
        self.seen(path).picture
    }

    fn texture(&mut self, ctx: &egui::Context, shot: &Shot) -> Result<TextureHandle, String> {
        self.seen(&shot.path)
            .texture
            .get_or_insert_with(|| load(ctx, &shot.path).map_err(|e| format!("{e:#}")))
            .clone()
    }

    /// Draws `shots` in rows, and returns the one clicked.
    pub fn thumbnails(&mut self, ui: &mut Ui, shots: &[Shot]) -> Option<usize> {
        if shots.is_empty() {
            return None;
        }
        let gap = ui.spacing().item_spacing.x;
        // Three to a row as far as the panel allows.
        let width = ((ui.available_width() - 2. * gap) / 3.)
            .floor()
            .clamp(96., 240.);
        let size = vec2(width, width * 0.7 + CAPTION);
        let mut clicked = None;
        ui.horizontal_wrapped(|ui| {
            for (index, shot) in shots.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                let name = format!("放大 {}", shot.caption);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name)
                });
                self.paint(ui, shot, rect);
                let mark = shot
                    .fingerprint
                    .as_ref()
                    .map_or_else(String::new, |f| format!("指纹：{f}\n"));
                let hover = format!("{}\n{mark}路径：{}", shot.caption, shot.path.display());
                if response.on_hover_text(hover).clicked() {
                    clicked = Some(index);
                }
            }
        });
        clicked
    }

    /// The picture fitted into `rect`, its caption underneath.
    fn paint(&mut self, ui: &Ui, shot: &Shot, rect: Rect) {
        let t = theme(ui.ctx());
        let area = Rect::from_min_max(rect.min, rect.max - vec2(0., CAPTION));
        ui.painter().rect_filled(area, 4., t.well);
        match self.texture(ui.ctx(), shot) {
            Ok(texture) => {
                let whole = Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.));
                ui.painter()
                    .image(texture.id(), fit(texture.size_vec2(), area), whole, Color32::WHITE);
            }
            Err(error) => {
                let galley = ui.painter().layout(
                    error,
                    egui::FontId::proportional(11.),
                    t.fail,
                    area.width() - 8.,
                );
                let at = Align2::CENTER_CENTER.anchor_size(area.center(), galley.size());
                ui.painter_at(area).galley(at.min, galley, t.fail);
            }
        }
        let under = Rect::from_min_max(area.left_bottom(), rect.max);
        ui.painter_at(under).text(
            under.center(),
            Align2::CENTER_CENTER,
            &shot.caption,
            egui::FontId::proportional(11.),
            t.fg2,
        );
    }

    pub fn open(&mut self, shots: Vec<Shot>, index: usize) {
        self.viewer = Some(Viewer {
            shots,
            single: Some(index),
        });
    }

    /// Escape closes the large view before it means anything else.
    pub fn close_on_escape(&mut self, ctx: &egui::Context) {
        if self.viewer.is_some()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.viewer = None;
        }
    }

    /// The large view. Called once a frame, after the thumbnails.
    pub fn show(&mut self, ctx: &egui::Context) {
        if let Some(mut viewer) = self.viewer.take() {
            let area = ctx.screen_rect().size() - vec2(80., 120.);
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::new("gallery")).show(ctx, |ui| {
                ui.set_width(area.x);
                ui.horizontal(|ui| {
                    let heading = viewer
                        .single
                        .map_or("并排对比", |i| viewer.shots[i].caption.as_str());
                    ui.label(title(theme(ui.ctx()), heading, 14.));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = icon_button(ui, icon::X, "关闭大图").clicked();
                        if viewer.shots.len() > 1
                            && viewer.single.is_some()
                            && button(ui, "并排对比", ButtonKind::Secondary).clicked()
                        {
                            viewer.single = None;
                        }
                    });
                });
                let (body, _) = ui.allocate_exact_size(area, Sense::hover());
                match viewer.single {
                    Some(index) => self.paint(ui, &viewer.shots[index], body),
                    None => {
                        let count = viewer.shots.len();
                        let columns = if count <= 3 {
                            count
                        } else {
                            (count as f32).sqrt().ceil() as usize
                        };
                        let cell = body.size()
                            / vec2(columns as f32, count.div_ceil(columns) as f32);
                        for (index, shot) in viewer.shots.iter().enumerate() {
                            let corner = vec2((index % columns) as f32, (index / columns) as f32);
                            let rect = Rect::from_min_size(body.min + corner * cell, cell).shrink(4.);
                            let response =
                                ui.interact(rect, ui.id().with(index), Sense::click());
                            let name = format!("单看 {}", shot.caption);
                            response.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name)
                            });
                            self.paint(ui, shot, rect);
                            if response.clicked() {
                                viewer.single = Some(index);
                            }
                        }
                    }
                }
            });
            if !close && !modal.should_close() {
                self.viewer = Some(viewer);
            }
        }
        self.seen.retain(|_, seen| std::mem::take(&mut seen.used));
    }
}

/// The largest rectangle of the shape of `size` in the middle of `area`.
fn fit(size: Vec2, area: Rect) -> Rect {
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * scale)
}

fn load(ctx: &egui::Context, path: &Path) -> anyhow::Result<TextureHandle> {
    let broken = || format!("无法显示图片 {}", path.display());
    let mut picture = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .with_context(broken)?
        .decode()
        .with_context(broken)?;
    let side = ctx.input(|i| i.max_texture_side).min(SCREEN_SIDE) as u32;
    if picture.width().max(picture.height()) > side {
        picture = picture.thumbnail(side, side);
    }
    let pixels = picture.into_rgba8();
    let size = [pixels.width() as usize, pixels.height() as usize];
    Ok(ctx.load_texture(
        path.display().to_string(),
        egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw()),
        egui::TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..egui::TextureOptions::LINEAR
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::super::probe::Probe;
    use super::*;
    use egui::Key;
    use std::fs;
    use weft::{flow::Flow, sys};

    /// A run stopped for a person who has three pictures to look at.
    #[test]
    fn pictures_stand_side_by_side_open_large_and_compare() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let dir = repo.join("workflows/a");
        fs::create_dir_all(dir.join("nodes"))?;
        image::RgbImage::from_pixel(64, 40, image::Rgb([200, 30, 30])).save(repo.join("red.png"))?;
        fs::write(
            dir.join("workflow.json"),
            r#"{"format":1,"name":"看图",
            "commands":{"shots":["node","-e","require('fs').copyFileSync('red.png', process.argv[1])","{make.one}"],
              "two":["node","-e","require('fs').copyFileSync('red.png', process.argv[1])","{make.two}"],
              "three":["node","-e","require('fs').copyFileSync('red.png', process.argv[1])","{make.three}"]},
            "nodes":[{"id":"make","title":"截图","kind":"command","reads":["run.requirement"],
               "run":["shots","two","three"],
               "gives":{"one":{"image":"参考图"},"two":{"image":"目标图"},"three":{"image":"本轮截图"}}},
             {"id":"approve","title":"确认","kind":"human",
              "reads":["make.one","make.two","make.three"]}]}"#,
        )?;
        fs::write(dir.join("nodes/make.md"), "截图")?;
        fs::write(dir.join("nodes/approve.md"), "看三张图")?;
        sys::git(&repo, &["init", "--quiet"])?;
        sys::git(&repo, &["add", "-A"])?;
        let identity = ["-c", "user.name=t", "-c", "user.email=t@t"];
        sys::git(&repo, &[&identity[..], &["commit", "--quiet", "-m", "base"]].concat())?;
        let home = temp.path().join("home");
        let engine = Flow::open_in(home.clone())?;
        let run = engine.start_text(&dir, &repo, "看图", &|_| {})?;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        install_fonts(&ctx);
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(&cc, None);
        app.db = Some(Flow::open_in(home)?);
        app.open(&dir)?;
        app.show_run(run)?;
        app.choose_node("approve", false)?;
        let mut ui = Probe::new(&ctx);
        ui.settle(&mut app);

        let captions = ["参考图", "目标图", "本轮截图"];
        let at: Vec<Pos2> = captions
            .iter()
            .map(|name| ui.find(|text, _| text.starts_with(name)))
            .collect();
        assert!(at.windows(2).all(|w| w[0].y == w[1].y && w[0].x < w[1].x), "{at:?}");

        ui.click(&mut app, at[1] - vec2(0., 30.));
        assert_eq!(app.gallery.viewer.as_ref().and_then(|v| v.single), Some(1));
        let compare = ui.find(|text, _| text == "并排对比");
        ui.click(&mut app, compare);
        assert_eq!(app.gallery.viewer.as_ref().map(|v| v.single), Some(None));
        let large: Vec<Pos2> = captions
            .iter()
            .map(|name| {
                ui.find(|text, pos| text.starts_with(name) && pos.y > at[0].y + 1.)
            })
            .collect();
        assert!(large.windows(2).all(|w| w[0].y == w[1].y && w[1].x - w[0].x > 250.), "{large:?}");
        ui.key(&mut app, Key::Escape, egui::Modifiers::NONE);
        assert!(app.gallery.viewer.is_none());
        assert!(app.canvas.selected.is_some());

        // What a review of the plan rested on shows the same way.
        let engine = app.db.as_ref().context("运行库")?;
        let made = engine.steps(run)?[0].id;
        let path = engine.outputs(made)?.into_iter().find(|o| o.name == "one").context("图")?.path;
        app.work.revisions = vec![weft::flow::Revision {
            version: None,
            parent: 1,
            source: weft::flow::Author::Ai,
            step: Some(made),
            verdict: weft::flow::Conclusion::Keep,
            reason: "再试一次".into(),
            evidence: serde_json::json!([{"name": "make.one", "path": path}]),
            expected: String::new(),
            changes: serde_json::json!([]),
            diff: String::new(),
            usage: serde_json::json!({}),
            withdrawn: false,
            created: String::new(),
            outcome: None,
        }];
        app.work.change_open = true;
        ui.settle(&mut app);
        let header = ui.find(|text, _| text == "依据 make.one");
        ui.click(&mut app, header);
        let caption = ui.find(|text, _| text == "make.one");
        ui.click(&mut app, caption - vec2(0., 30.));
        assert_eq!(app.gallery.viewer.as_ref().and_then(|v| v.single), Some(0));
        Ok(())
    }
}
