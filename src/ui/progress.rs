//! How far the step on show has got: its time, its task list and its files.
use super::*;
use super::gallery::{Gallery, Shot};
use egui::Ui;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use weft::flow::{self, FileScan, Flow, Node, Progress, Step, StepFile, TaskStatus};

/// How long after a listing of a running step's files the next one starts.
const RESCAN: Duration = Duration::from_secs(3);
/// Up to this many files are all shown; more fold up by directory.
const UNFOLDED: usize = 8;
/// As many pictures and other files of one directory as are drawn.
const SHOTS: usize = 12;
const NAMES: usize = 40;

#[derive(Default)]
struct Files {
    list: Vec<StepFile>,
    error: Option<String>,
    busy: bool,
    /// When the newest listing started; none if another is wanted at once.
    started: Option<Instant>,
    /// Files written again since they were last listed.
    stale: Vec<PathBuf>,
}

fn lock(files: &Mutex<Files>) -> MutexGuard<'_, Files> {
    files.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub(super) struct StepProgress {
    data: Option<Progress>,
    scan: Option<FileScan>,
    /// Filled by another thread, as git takes a moment.
    files: Arc<Mutex<Files>>,
}

impl StepProgress {
    pub fn update(&mut self, db: &Flow, run: i64, step: &Step, node: Option<&Node>) -> Result<()> {
        self.data = Some(db.progress(step, node)?);
        let scan = Some(db.file_scan(run, step)?);
        if scan != self.scan {
            self.scan = scan;
            lock(&self.files).started = None;
        }
        Ok(())
    }

    pub fn render(
        &self,
        ui: &mut Ui,
        gallery: &mut Gallery,
        detail: &mut Option<(String, String)>,
    ) {
        let (Some(data), Some(scan)) = (&self.data, &self.scan) else {
            return;
        };
        let t = theme(ui.ctx());
        ui.add_space(6.);
        ui.label(title(t, "进展", 12.));
        let elapsed = if scan.running() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |now| now.as_secs().saturating_sub(data.since))
        } else {
            data.elapsed_seconds
        };
        let line = RichText::new(flow::progress_line(data, elapsed))
            .size(11.)
            .color(t.fg3);
        ui.add(egui::Label::new(line).wrap());
        for task in &data.tasks {
            let (mark, color) = match task.status {
                TaskStatus::Done => (icon::CHECK_CIRCLE, t.fg3),
                TaskStatus::Doing => (icon::CIRCLE_NOTCH, t.strong),
                TaskStatus::Todo => (icon::CIRCLE_DASHED, t.fg2),
            };
            let text = RichText::new(format!("{mark}  {}", task.text))
                .size(12.)
                .color(color);
            ui.add(egui::Label::new(text).wrap());
        }
        self.list(ui, scan);
        let mut files = lock(&self.files);
        for path in files.stale.drain(..) {
            gallery.forget(&path);
        }
        if let Some(error) = &files.error {
            ui.weak(format!("读不到这一步的文件：{error}"));
        }
        show(ui, &files.list, &scan.product, gallery, detail);
    }

    /// Starts another listing if one is due.
    fn list(&self, ui: &Ui, scan: &FileScan) {
        let mut files = lock(&self.files);
        let due = files
            .started
            .is_none_or(|at| scan.running() && at.elapsed() >= RESCAN);
        if files.busy || !due {
            return;
        }
        files.busy = true;
        files.started = Some(Instant::now());
        let (scan, shared, ctx) = (scan.clone(), self.files.clone(), ui.ctx().clone());
        std::thread::spawn(move || {
            let listed = scan.run();
            let mut files = lock(&shared);
            files.busy = false;
            match listed {
                Ok(list) => {
                    let again: Vec<_> = list
                        .iter()
                        .filter(|new| {
                            files
                                .list
                                .iter()
                                .any(|old| old.path == new.path && old.modified != new.modified)
                        })
                        .map(|file| flow::step_path(&scan.product, file))
                        .collect();
                    files.stale.extend(again);
                    files.list = list;
                    files.error = None;
                }
                // A list read before stays up.
                Err(error) if files.list.is_empty() => files.error = Some(format!("{error:#}")),
                Err(_) => {}
            }
            ctx.request_repaint();
        });
    }
}

fn show(
    ui: &mut Ui,
    files: &[StepFile],
    product: &Path,
    gallery: &mut Gallery,
    detail: &mut Option<(String, String)>,
) {
    if files.is_empty() {
        return;
    }
    let t = theme(ui.ctx());
    ui.weak(format!("文件 · {} 个", files.len()));
    let folding = files.len() > UNFOLDED;
    for (directory, inside) in flow::by_directory(files) {
        let place = if directory.is_empty() {
            "根目录".to_owned()
        } else {
            format!("{directory}/")
        };
        let open = if folding {
            let label = format!("{place} · {} 个", inside.len());
            let id = egui::Id::new(("step_files", product, directory));
            super::chat::fold(ui, id, &label, t.fg2, false)
        } else {
            ui.label(RichText::new(place).size(12.).color(t.fg2));
            true
        };
        if !open {
            continue;
        }
        let (mut shots, mut others) = (Vec::new(), Vec::new());
        for file in inside {
            let path = flow::step_path(product, file);
            let name = file.path.rsplit('/').next().unwrap_or(&file.path);
            let mark = if file.new { "" } else { " · 改" };
            if gallery.is_picture(&path) {
                shots.push(Shot {
                    caption: format!("{name}{mark}"),
                    path,
                    fingerprint: None,
                });
            } else {
                others.push((format!("{name}{mark}"), path));
            }
        }
        let hidden = shots.len().saturating_sub(SHOTS) + others.len().saturating_sub(NAMES);
        ui.horizontal_wrapped(|ui| {
            for (label, path) in others.iter().take(NAMES) {
                let hover = format!("路径：{}", path.display());
                super::inspector::file_button(ui, label, path, &hover, detail);
            }
        });
        let drawn = &shots[..shots.len().min(SHOTS)];
        if let Some(index) = gallery.thumbnails(ui, drawn) {
            shots.truncate(SHOTS);
            gallery.open(shots, index);
        }
        if hidden > 0 {
            ui.weak(format!("还有 {hidden} 个没有列出"));
        }
    }
}
