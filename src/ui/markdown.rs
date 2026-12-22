//! Markdown in the bundled fonts and the active theme. Everything is shown in
//! full, its text can be selected, and code blocks can be copied.

use super::*;
use eframe::egui::{
    FontFamily, FontId, Sense, Ui,
    text::{LayoutJob, TextFormat},
    vec2,
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::hash::{DefaultHasher, Hash, Hasher};

const TEXT: f32 = 13.;
const GAP: f32 = 8.;
/// The narrowest a table column is squeezed to.
const COLUMN_MIN: f32 = 48.;

/// A stretch of text in one style.
#[derive(Default, Clone)]
struct Span {
    text: String,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

enum Block {
    Text(Vec<Span>),
    Heading(HeadingLevel, Vec<Span>),
    Code(String, String),
    /// The first number of an ordered list, and each item's blocks.
    List(Option<u64>, Vec<Vec<Block>>),
    Quote(Vec<Block>),
    /// Rows of cells, the first being the header.
    Table(Vec<Vec<Vec<Span>>>),
    Rule,
}

fn parse(text: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut events = Parser::new_ext(text, options);
    blocks(&mut events)
}

/// Blocks up to the end of the element being read.
fn blocks(events: &mut Parser) -> Vec<Block> {
    let mut result = Vec::new();
    // Text of a tight list item, which has no paragraph around it.
    let mut loose = Vec::new();
    let mut style = Span::default();
    while let Some(event) = events.next() {
        if inline(&event, &mut style, &mut loose) {
            continue;
        }
        let block = match event {
            Event::Start(Tag::Paragraph) => Block::Text(spans(events)),
            Event::Start(Tag::Heading { level, .. }) => Block::Heading(level, spans(events)),
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(name) => name.into_string(),
                    _ => String::new(),
                };
                Block::Code(language, plain(events))
            }
            Event::Start(Tag::List(first)) => {
                let mut items = Vec::new();
                while let Some(Event::Start(Tag::Item)) = events.next() {
                    items.push(blocks(events));
                }
                Block::List(first, items)
            }
            Event::Start(Tag::BlockQuote(_)) => Block::Quote(blocks(events)),
            Event::Start(Tag::Table(_)) => Block::Table(table(events)),
            Event::Start(Tag::HtmlBlock) => Block::Text(vec![Span {
                text: plain(events).trim_end().to_owned(),
                ..Span::default()
            }]),
            Event::Rule => Block::Rule,
            Event::End(_) => break,
            _ => continue,
        };
        if !loose.is_empty() {
            result.push(Block::Text(std::mem::take(&mut loose)));
        }
        result.push(block);
    }
    if !loose.is_empty() {
        result.push(Block::Text(loose));
    }
    result
}

/// Takes an event that is part of a line of text into `out`.
fn inline(event: &Event, style: &mut Span, out: &mut Vec<Span>) -> bool {
    let mut push = |text: &str, code: bool| {
        out.push(Span {
            text: text.to_owned(),
            code,
            ..style.clone()
        })
    };
    match event {
        // HTML is shown as written.
        Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => push(text, false),
        Event::Code(text) => push(text, true),
        // Replies are laid out by their line breaks, as they were written.
        Event::SoftBreak | Event::HardBreak => push("\n", false),
        Event::TaskListMarker(done) => push(
            &format!(
                "{} ",
                if *done {
                    icon::CHECK_SQUARE
                } else {
                    icon::SQUARE
                }
            ),
            false,
        ),
        Event::Start(Tag::Strong) => style.bold = true,
        Event::End(TagEnd::Strong) => style.bold = false,
        Event::Start(Tag::Emphasis) => style.italic = true,
        Event::End(TagEnd::Emphasis) => style.italic = false,
        Event::Start(Tag::Strikethrough) => style.strike = true,
        Event::End(TagEnd::Strikethrough) => style.strike = false,
        Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
            style.link = Some(dest_url.to_string());
        }
        Event::End(TagEnd::Link | TagEnd::Image) => style.link = None,
        _ => return false,
    }
    true
}

/// The text of a paragraph, heading or cell, up to its end.
fn spans(events: &mut Parser) -> Vec<Span> {
    let mut out = Vec::new();
    let mut style = Span::default();
    for event in events.by_ref() {
        if !inline(&event, &mut style, &mut out) && matches!(event, Event::End(_)) {
            break;
        }
    }
    out
}

fn plain(events: &mut Parser) -> String {
    spans(events).into_iter().map(|span| span.text).collect()
}

fn table(events: &mut Parser) -> Vec<Vec<Vec<Span>>> {
    let mut rows: Vec<Vec<Vec<Span>>> = Vec::new();
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => rows.push(Vec::new()),
            Event::Start(Tag::TableCell) => {
                let cell = spans(events);
                if let Some(row) = rows.last_mut() {
                    row.push(cell);
                }
            }
            Event::End(TagEnd::Table) => break,
            _ => {}
        }
    }
    rows
}

fn job(t: &Theme, spans: &[Span], size: f32, strong: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    for span in spans {
        let bold = strong || span.bold;
        let font = if span.code {
            FontId::new(size - 1., FontFamily::Monospace)
        } else if bold {
            title_font(size)
        } else {
            FontId::proportional(size)
        };
        let color = if span.link.is_some() {
            t.accent
        } else if bold {
            t.strong
        } else {
            t.fg
        };
        let mut format = TextFormat {
            font_id: font,
            color,
            italics: span.italic,
            line_height: Some((size * 1.6).round()),
            ..TextFormat::default()
        };
        if span.code {
            format.background = t.chip;
            // Sits on the line of the text around it, not at the top of its row.
            format.line_height = None;
            format.valign = egui::Align::Center;
        }
        if span.link.is_some() {
            format.underline = Stroke::new(1.0_f32, t.accent);
        }
        if span.strike {
            format.strikethrough = Stroke::new(1.0_f32, color);
        }
        job.append(&span.text, 0., format);
    }
    job
}

/// One wrapped, selectable run of text whose links open when clicked.
fn text_block(ui: &mut Ui, spans: &[Span], size: f32, strong: bool) {
    let mut job = job(theme(ui.ctx()), spans, size, strong);
    if !spans.iter().any(|s| s.link.is_some()) {
        ui.add(egui::Label::new(job).wrap().selectable(true));
        return;
    }
    job.wrap.max_width = ui.available_width();
    let galley = ui.fonts(|f| f.layout_job(job.clone()));
    let response = ui.add(
        egui::Label::new(job)
            .wrap()
            .selectable(true)
            .sense(Sense::click()),
    );
    let Some(pointer) = response.hover_pos() else {
        return;
    };
    let at = pointer - response.rect.min;
    let cursor = galley.cursor_from_pos(at);
    // Past the end of a row the nearest character is not under the pointer.
    if (galley.pos_from_cursor(&cursor).center().x - at.x).abs() > size {
        return;
    }
    let mut end = 0;
    let link = spans
        .iter()
        .find(|span| {
            end += span.text.chars().count();
            cursor.ccursor.index < end
        })
        .and_then(|span| span.link.as_deref());
    if let Some(url) = link {
        let clicked = response.clicked();
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(url);
        if clicked {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
}

fn code(ui: &mut Ui, language: &str, text: &str) {
    let t = theme(ui.ctx());
    let text = text.trim_end_matches('\n');
    egui::Frame::new()
        .fill(t.input)
        .stroke(Stroke::new(1.0_f32, t.groove))
        .corner_radius(5)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(language).size(11.).color(t.fg3));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let copy = RichText::new(format!("{}  复制", icon::COPY))
                        .size(11.)
                        .color(t.fg2);
                    if ui
                        .add(egui::Button::new(copy).frame(false))
                        .on_hover_text("复制代码")
                        .clicked()
                    {
                        ui.ctx().copy_text(text.to_owned());
                    }
                });
            });
            ui.add(
                egui::Label::new(RichText::new(text).monospace().color(t.fg))
                    .wrap()
                    .selectable(true),
            );
        });
}

fn list(ui: &mut Ui, first: Option<u64>, items: &[Vec<Block>]) {
    let t = theme(ui.ctx());
    let marker = |i: usize| {
        let text = first.map_or("•".into(), |n| format!("{}.", n + i as u64));
        let span = Span {
            text,
            ..Span::default()
        };
        job(t, &[span], TEXT, false)
    };
    // Every marker gets the room of the widest, so the items line up.
    let width = (0..items.len())
        .map(|i| ui.fonts(|f| f.layout_job(marker(i)).size().x.ceil()))
        .fold(10., f32::max);
    for (i, item) in items.iter().enumerate() {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.allocate_ui_with_layout(
                vec2(width, TEXT * 1.6),
                egui::Layout::right_to_left(egui::Align::Min),
                |ui| {
                    ui.set_min_width(width);
                    ui.add(egui::Label::new(marker(i)).extend());
                },
            );
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                show(ui, item, 2.);
            });
        });
    }
}

fn table_block(ui: &mut Ui, rows: &[Vec<Vec<Span>>]) {
    const PAD: f32 = 8.;
    let t = theme(ui.ctx());
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return;
    }
    // Each column as wide as its longest cell, the wide ones giving way when
    // there is not room for all.
    let mut widths = vec![COLUMN_MIN; columns];
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let galley = ui.fonts(|f| f.layout_job(job(t, cell, TEXT, r == 0)));
            widths[c] = widths[c].max(galley.size().x.ceil() + 1.);
        }
    }
    let room = (ui.available_width() - PAD * 2. * columns as f32).max(0.);
    if widths.iter().sum::<f32>() > room {
        let mut open: Vec<usize> = (0..columns).collect();
        let mut left = room;
        // Columns narrower than an even share keep their width.
        while let Some(at) = open
            .iter()
            .position(|&c| widths[c] <= left / open.len() as f32)
        {
            left -= widths[open.remove(at)];
        }
        let share = left / open.len().max(1) as f32;
        let share = share.max(COLUMN_MIN);
        for c in open {
            widths[c] = share;
        }
    }
    let total = widths.iter().sum::<f32>() + PAD * 2. * columns as f32;
    let rule = |ui: &mut Ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(total, 1.), Sense::hover());
        ui.painter()
            .hline(rect.x_range(), rect.center().y, Stroke::new(1.0_f32, t.groove));
    };
    // Many columns in a narrow place scroll sideways.
    egui::ScrollArea::horizontal().show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(0., 3.);
        rule(ui);
        for (r, row) in rows.iter().enumerate() {
            ui.horizontal_top(|ui| {
                for (c, width) in widths.iter().enumerate() {
                    ui.add_space(PAD);
                    ui.allocate_ui_with_layout(
                        vec2(*width, TEXT * 1.6),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(*width);
                            if let Some(cell) = row.get(c) {
                                text_block(ui, cell, TEXT, r == 0);
                            }
                        },
                    );
                    ui.add_space(PAD);
                }
            });
            rule(ui);
        }
    });
}

fn show(ui: &mut Ui, blocks: &[Block], gap: f32) {
    let t = theme(ui.ctx());
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            ui.add_space(gap);
        }
        ui.push_id(i, |ui| match block {
            Block::Text(spans) => text_block(ui, spans, TEXT, false),
            Block::Heading(level, spans) => {
                let size = match level {
                    HeadingLevel::H1 => 19.,
                    HeadingLevel::H2 => 16.5,
                    HeadingLevel::H3 => 14.5,
                    _ => TEXT,
                };
                text_block(ui, spans, size, true);
            }
            Block::Code(language, text) => code(ui, language, text),
            Block::List(first, items) => list(ui, *first, items),
            Block::Quote(inner) => {
                let quote = egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 12,
                        ..egui::Margin::ZERO
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        show(ui, inner, gap);
                    });
                let rect = quote.response.rect;
                ui.painter().vline(
                    rect.left() + 2.,
                    rect.y_range(),
                    Stroke::new(2.0_f32, t.branch),
                );
            }
            Block::Table(rows) => table_block(ui, rows),
            Block::Rule => {
                ui.separator();
            }
        });
    }
}

/// Markdown in full. `id` tells apart the texts shown beside each other.
pub(super) fn prose_block(ui: &mut Ui, id: impl Hash, text: &str) {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    ui.push_id(("prose", hasher.finish()), |ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        show(ui, &parse(text), GAP);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_reply_is_drawn_whole_without_its_markup() {
        let mut reply = String::from(
            "# 结论\n\n**重点**和*斜体*、`cargo test`、[链接](https://example.com)\n\n\
             > 引用\n\n| 列一 | 列二 |\n| --- | --- |\n| 甲 | 乙 |\n\n```rust\nfn main() {}\n```\n\n",
        );
        for i in 1..=60 {
            reply.push_str(&format!("{i}. 第 {i} 项\n"));
        }
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        for palette in THEMES {
            apply_theme(&ctx, palette);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600., 4000.))),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| prose_block(ui, 1, &reply));
            });
            let drawn: Vec<_> = out
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            let all = drawn.join("\n");
            for part in [
                "结论",
                "重点和斜体、cargo test、链接",
                "引用",
                "列一",
                "乙",
                "fn main() {}",
                "复制",
                "第 60 项",
            ] {
                assert!(all.contains(part), "缺少 {part}: {all}");
            }
            for markup in ["**", "`", "](", "| ---", "展开"] {
                assert!(!all.contains(markup), "不该出现 {markup}: {all}");
            }
        }
    }
}
