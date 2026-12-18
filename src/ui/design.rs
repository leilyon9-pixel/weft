use eframe::egui::{
    self, Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Response, RichText, Sense,
    Stroke, Ui, Vec2, pos2, vec2,
};
pub(super) use egui_phosphor::regular as icon;

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Every interface color. Interface code reads the active theme's fields and
/// never branches on which theme is active.
pub(super) struct Theme {
    pub(super) key: &'static str,
    pub(super) name: &'static str,
    pub(super) shell: Color32,
    pub(super) well: Color32,
    pub(super) input: Color32,
    pub(super) groove: Color32,
    pub(super) card: Color32,
    pub(super) hover: Color32,
    pub(super) sel: Color32,
    pub(super) chip: Color32,
    pub(super) kbd: Color32,
    pub(super) branch: Color32,
    pub(super) wire: Color32,
    pub(super) fg: Color32,
    pub(super) strong: Color32,
    pub(super) fg2: Color32,
    pub(super) fg3: Color32,
    pub(super) ph: Color32,
    pub(super) accent: Color32,
    pub(super) btn: Color32,
    pub(super) btnfg: Color32,
    pub(super) popup: Color32,
    pub(super) ok: Color32,
    pub(super) run: Color32,
    pub(super) fail: Color32,
}

pub(super) static ONE_DARK: Theme = Theme {
    key: "one-dark",
    name: "One Dark",
    shell: hex(0x282c34),
    well: hex(0x21252b),
    input: hex(0x1d1f23),
    groove: hex(0x363c46),
    card: hex(0x282e36),
    hover: hex(0x2c313a),
    sel: hex(0x323842),
    chip: hex(0x30333d),
    kbd: hex(0x373b41),
    branch: hex(0x6b778a),
    wire: hex(0x3e4452),
    fg: hex(0xc4cbd6),
    strong: hex(0xe5e9f0),
    fg2: hex(0xa3adbb),
    fg3: hex(0x969fac),
    ph: hex(0x969fac),
    accent: hex(0x61afef),
    btn: hex(0x315f87),
    btnfg: hex(0xffffff),
    popup: hex(0x21252b),
    ok: hex(0x98c379),
    run: hex(0xe5c07b),
    fail: hex(0xe06c75),
};

pub(super) static WARM_INK: Theme = Theme {
    key: "warm-ink",
    name: "暖墨",
    shell: hex(0x2a2926),
    well: hex(0x211f1d),
    input: hex(0x1c1b19),
    groove: hex(0x413d37),
    card: hex(0x2b2927),
    hover: hex(0x302e2b),
    sel: hex(0x3a3733),
    chip: hex(0x35322e),
    kbd: hex(0x3d3a36),
    branch: hex(0x797167),
    wire: hex(0x4a4641),
    fg: hex(0xc4bfb7),
    strong: hex(0xece8e2),
    fg2: hex(0xa8a39b),
    fg3: hex(0xa59f95),
    ph: hex(0xa59f95),
    accent: hex(0xd9825b),
    btn: hex(0x875237),
    btnfg: hex(0xece8e2),
    popup: hex(0x211f1d),
    ok: hex(0x9cc286),
    run: hex(0xe2b45e),
    fail: hex(0xe27463),
};

pub(super) static THEMES: [&Theme; 2] = [&ONE_DARK, &WARM_INK];
/// Windows convention for the close button; identical in every theme.
pub(super) const CLOSE_HOVER: Color32 = hex(0xc42b3a);
pub(super) const CLOSE_HOVER_FG: Color32 = Color32::WHITE;
/// Popup menus are the only elements with a shadow.
const POPUP_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 8],
    blur: 24,
    spread: 0,
    color: Color32::from_black_alpha(115),
};

pub(super) const CARD: Vec2 = vec2(196., 52.);
pub(super) const PANEL_HEADER: f32 = 32.;
pub(super) const TITLE_HEIGHT: f32 = 38.;
pub(super) const STATUS_HEIGHT: f32 = 24.;
pub(super) const LEFT_WIDTH: f32 = 184.;
pub(super) const RIGHT_WIDTH: f32 = 264.;
pub(super) const DOCK_WIDTH: f32 = 720.;

fn theme_id() -> egui::Id {
    egui::Id::new("pinode-theme")
}

pub(super) fn theme(ctx: &egui::Context) -> &'static Theme {
    ctx.data(|d| d.get_temp::<&'static Theme>(theme_id()))
        .unwrap_or(&ONE_DARK)
}

pub(super) fn find_theme(key: &str) -> &'static Theme {
    THEMES
        .into_iter()
        .find(|t| t.key == key)
        .unwrap_or(&ONE_DARK)
}

pub(super) fn apply_theme(ctx: &egui::Context, t: &'static Theme) {
    ctx.data_mut(|d| d.insert_temp(theme_id(), t));
    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    let mut v = egui::Visuals::dark();
    v.panel_fill = t.shell;
    v.window_fill = t.popup;
    v.extreme_bg_color = t.input;
    v.faint_bg_color = t.well;
    v.code_bg_color = t.input;
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = POPUP_SHADOW;
    v.window_stroke = Stroke::new(1.0f32, t.groove);
    v.window_corner_radius = 6.into();
    v.menu_corner_radius = 6.into();
    v.selection.bg_fill = t.sel;
    v.selection.stroke = Stroke::new(1.0f32, t.strong);
    v.hyperlink_color = t.fg;
    v.text_cursor.stroke.color = t.strong;
    v.warn_fg_color = t.run;
    v.error_fg_color = t.fail;
    v.button_frame = true;
    for (w, fill, weak, text) in [
        (&mut v.widgets.noninteractive, t.shell, t.shell, t.fg),
        (&mut v.widgets.inactive, t.chip, Color32::TRANSPARENT, t.fg),
        (&mut v.widgets.hovered, t.hover, t.hover, t.strong),
        (&mut v.widgets.active, t.sel, t.sel, t.strong),
        (&mut v.widgets.open, t.sel, t.sel, t.strong),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = weak;
        w.bg_stroke = Stroke::new(1.0f32, t.groove);
        w.fg_stroke = Stroke::new(1.0f32, text);
        w.corner_radius = 3.into();
        w.expansion = 0.;
    }
    style.visuals = v;
    style.spacing.item_spacing = vec2(6., 3.);
    style.spacing.button_padding = vec2(9., 3.);
    style.spacing.interact_size.y = 24.;
    style.spacing.text_edit_width = 240.;
    style.spacing.menu_margin = egui::Margin::same(6);
    for (text, font) in [
        (egui::TextStyle::Body, FontId::proportional(13.)),
        (egui::TextStyle::Button, FontId::proportional(13.)),
        (egui::TextStyle::Small, FontId::proportional(12.)),
        (egui::TextStyle::Monospace, FontId::monospace(12.)),
        (egui::TextStyle::Heading, FontId::new(14., strong_family())),
    ] {
        style.text_styles.insert(text, font);
    }
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub(super) const CODE_FONTS: [&str; 2] = ["JetBrains Mono", "Maple Mono NF CN"];

fn strong_family() -> FontFamily {
    FontFamily::Name("strong".into())
}

/// Medium-weight heading in the strong color.
pub(super) fn title(t: &Theme, text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .family(strong_family())
        .size(size)
        .color(t.strong)
}

pub(super) fn title_font(size: f32) -> FontId {
    FontId::new(size, strong_family())
}

/// Bundle both interface weights so the metrics are consistent across platforms.
pub(super) fn install_fonts(ctx: &egui::Context, code_font: &str) {
    let mut fonts = egui::FontDefinitions::default();
    let code: &'static [u8] = match code_font {
        "Maple Mono NF CN" => include_bytes!("../../assets/fonts/MapleMono-NF-CN-Regular.ttf"),
        _ => include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"),
    };
    for (key, data) in [
        ("code", code),
        (
            "source-han",
            include_bytes!("../../assets/fonts/SourceHanSansCN-Regular.otf").as_slice(),
        ),
        (
            "source-han-medium",
            include_bytes!("../../assets/fonts/SourceHanSansCN-Medium.otf").as_slice(),
        ),
        ("phosphor", egui_phosphor::Variant::Regular.font_bytes()),
    ] {
        fonts
            .font_data
            .insert(key.into(), egui::FontData::from_static(data).into());
    }
    let defaults = fonts.families[&FontFamily::Proportional].clone();
    let family = |lead: &[&str]| {
        lead.iter()
            .map(|key| (*key).to_owned())
            .chain(defaults.iter().cloned())
            .collect::<Vec<_>>()
    };
    let proportional = family(&["source-han", "phosphor"]);
    let monospace = family(&["code", "source-han", "phosphor"]);
    let strong = family(&["source-han-medium", "phosphor", "source-han"]);
    fonts
        .families
        .insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Monospace, monospace);
    fonts.families.insert(strong_family(), strong);
    ctx.set_fonts(fonts);
}

// ---- Shared widgets -------------------------------------------------------

pub(super) fn status_color(t: &Theme, status: &str) -> Color32 {
    match status {
        "通过" => t.ok,
        "运行中" | "等待" => t.run,
        "不通过" | "中断" => t.fail,
        _ => t.fg3,
    }
}

pub(super) fn status_dot(p: &Painter, center: Pos2, t: &Theme, status: &str, radius: f32) {
    let color = status_color(t, status);
    match status {
        "运行中" => {
            p.circle_stroke(center, radius.max(4.), Stroke::new(1.6_f32, color));
        }
        "不通过" | "中断" => {
            p.circle_filled(center, radius.max(5.), color);
            p.line_segment(
                [center - vec2(0., 3.), center],
                Stroke::new(1.4_f32, t.input),
            );
            p.circle_filled(center + vec2(0., 2.3), 0.85, t.input);
        }
        _ => {
            p.circle_filled(center, radius, color);
        }
    }
}

/// An icon glyph centered at `center`; `flipped` mirrors symmetric glyphs.
pub(super) fn glyph(
    p: &Painter,
    center: Pos2,
    glyph: &str,
    size: f32,
    color: Color32,
    flipped: bool,
) {
    let galley = p.layout_no_wrap(glyph.to_owned(), FontId::proportional(size), color);
    let half = galley.size() / 2.;
    let shape = if flipped {
        egui::epaint::TextShape::new(center + half, galley, color).with_angle(std::f32::consts::PI)
    } else {
        egui::epaint::TextShape::new(center - half, galley, color)
    };
    p.add(shape);
}

/// One line of text starting at `left_center`, truncated with an ellipsis.
pub(super) fn line(
    p: &Painter,
    left_center: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Rect {
    let mut job =
        egui::text::LayoutJob::simple_singleline(first_line(text).to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(0.));
    let galley = p.layout_job(job);
    let rect = Align2::LEFT_CENTER.anchor_size(left_center, galley.size());
    p.galley(rect.min, galley, color);
    rect
}

/// Titles may be whole prompts; headings show only their first line.
pub(super) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Monospace text in an input-colored block. Text longer than 12 lines
/// starts folded behind an "expand all" link.
pub(super) fn code_block(ui: &mut Ui, id: impl std::hash::Hash, text: &str) {
    const FOLDED_LINES: usize = 12;
    let t = theme(ui.ctx());
    let id = ui.id().with(("code_block", id));
    let text = text.trim_end();
    let long = text.lines().count() > FOLDED_LINES;
    let expanded = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let shown = if long && !expanded {
        text.lines()
            .take(FOLDED_LINES)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.to_owned()
    };
    egui::Frame::new()
        .fill(t.input)
        .stroke(Stroke::new(1.0f32, t.groove))
        .corner_radius(5)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(shown).monospace().color(t.fg)).selectable(true));
        });
    if long
        && ui
            .link(
                RichText::new(if expanded { "收起" } else { "展开全部" })
                    .size(12.)
                    .color(t.fg),
            )
            .clicked()
    {
        ui.data_mut(|d| d.insert_temp(id, !expanded));
    }
}

/// Readable prose with an expandable preview, keeping logs in code_block.
pub(super) fn prose_block(ui: &mut Ui, id: impl std::hash::Hash, text: &str) {
    let lines: Vec<_> = text.trim_end().lines().collect();
    let long = lines.len() > 10 || text.chars().count() > 700;
    let id = ui.id().with(("prose", id));
    let expanded = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let shown = if long && !expanded {
        lines
            .iter()
            .take(10)
            .copied()
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(700)
            .collect::<String>()
            + "…"
    } else {
        text.trim_end().to_owned()
    };
    ui.add(egui::Label::new(shown).wrap().selectable(true));
    if long
        && ui
            .link(if expanded {
                "收起内容"
            } else {
                "展开完整内容"
            })
            .clicked()
    {
        ui.data_mut(|d| d.insert_temp(id, !expanded));
    }
}

/// The first line of `text`, cut to `max` characters with an ellipsis.
pub(super) fn short(text: &str, max: usize) -> String {
    let first = first_line(text);
    if first.chars().count() > max || text.lines().nth(1).is_some() {
        first.chars().take(max).chain(['…']).collect()
    } else {
        first.to_owned()
    }
}

/// Chevron used by every drop-down instead of egui's triangle.
pub(super) fn caret(
    ui: &Ui,
    rect: Rect,
    visuals: &egui::style::WidgetVisuals,
    _open: bool,
    _side: egui::AboveOrBelow,
) {
    glyph(
        ui.painter(),
        rect.center(),
        icon::CARET_DOWN,
        12.,
        visuals.fg_stroke.color,
        false,
    );
}

/// Chevron for collapsible sections, pointing down once open.
pub(super) fn disclosure(ui: &mut Ui, openness: f32, response: &Response) {
    glyph(
        ui.painter(),
        response.rect.center(),
        if openness > 0.5 {
            icon::CARET_DOWN
        } else {
            icon::CARET_RIGHT
        },
        14.,
        ui.style().interact(response).fg_stroke.color,
        false,
    );
}

pub(super) fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    icon_button_with(ui, icon, tip, 28., false)
}

pub(super) fn icon_button_with(
    ui: &mut Ui,
    icon: &str,
    tip: &str,
    side: f32,
    flipped: bool,
) -> Response {
    let t = theme(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tip));
    if ui.is_rect_visible(rect) {
        let hot = response.hovered() && ui.is_enabled();
        if response.is_pointer_button_down_on() || response.has_focus() {
            ui.painter().rect_filled(rect, 3, t.sel);
        } else if hot {
            ui.painter().rect_filled(rect, 3, t.hover);
        }
        focus_ring(ui, &response);
        let size = if side < 26. { 14. } else { 16. };
        glyph(
            ui.painter(),
            rect.center(),
            icon,
            size,
            if !ui.is_enabled() {
                t.fg3
            } else if hot {
                t.strong
            } else {
                t.fg
            },
            flipped,
        );
    }
    response.on_hover_text(tip).on_disabled_hover_text(tip)
}

pub(super) fn focus_ring(ui: &Ui, response: &Response) {
    if response.has_focus() && ui.is_enabled() {
        ui.painter().rect_stroke(
            response.rect.shrink(1.),
            3,
            Stroke::new(1.0_f32, theme(ui.ctx()).accent),
            egui::StrokeKind::Inside,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Primary,
    Secondary,
    Ghost,
}

pub(super) fn button(ui: &mut Ui, text: &str, kind: Kind) -> Response {
    let t = theme(ui.ctx());
    let (fill, color) = match kind {
        Kind::Primary => (Some(t.btn), t.btnfg),
        Kind::Secondary => (Some(t.chip), t.fg),
        Kind::Ghost => (None, t.fg),
    };
    let mut b = egui::Button::new(RichText::new(text).color(color))
        .stroke(Stroke::NONE)
        .corner_radius(3)
        .min_size(vec2(0., 24.));
    if let Some(fill) = fill {
        b = b.fill(fill);
    }
    let response = ui.add(b);
    if response.hovered() || response.is_pointer_button_down_on() {
        ui.painter().rect_stroke(
            response.rect.shrink(0.5),
            3,
            Stroke::new(1.0_f32, t.accent),
            egui::StrokeKind::Inside,
        );
    }
    focus_ring(ui, &response);
    response
}

/// What a list row shows before its title.
pub(super) enum Lead<'a> {
    Icon(&'a str),
    Status(&'a str),
}

/// One-line navigation row with space reserved for a trailing label or shortcut.
pub(super) fn row(
    ui: &mut Ui,
    selected: bool,
    lead: Lead,
    title: &str,
    trailing: Option<&str>,
    keys: &[&str],
) -> Response {
    let t = theme(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            title,
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 5, t.sel);
    } else if response.hovered() || response.has_focus() {
        p.rect_filled(rect, 5, t.hover);
    }
    focus_ring(ui, &response);
    let first = rect.center().y;
    let lead_center = pos2(rect.left() + 12., first);
    match lead {
        Lead::Icon(icon) => glyph(p, lead_center, icon, 16., t.fg, false),
        Lead::Status(status) => status_dot(p, lead_center, t, status, 3.5),
    }
    let mut right = rect.right() - 9.;
    for (i, key) in keys.iter().enumerate().rev() {
        let galley = p.layout_no_wrap((*key).to_owned(), FontId::proportional(11.), t.fg);
        let chip = Rect::from_min_size(
            pos2(right - galley.size().x - 10., first - 8.5),
            vec2(galley.size().x + 10., 17.),
        );
        p.rect_filled(chip, 3, t.kbd);
        p.galley(chip.center() - galley.size() / 2., galley, t.fg);
        right = chip.left() - 3.;
        if i > 0 {
            let plus = p.text(
                pos2(right, first),
                Align2::RIGHT_CENTER,
                "+",
                FontId::proportional(11.),
                t.fg,
            );
            right = plus.left() - 3.;
        }
    }
    if let Some(label) = trailing {
        let bounds = p.text(
            pos2(right, first),
            Align2::RIGHT_CENTER,
            label,
            FontId::proportional(11.),
            t.fg2,
        );
        right = bounds.left() - 4.;
    }
    let left = rect.left() + 25.;
    line(
        p,
        pos2(left, first),
        title,
        FontId::proportional(13.),
        if selected { t.strong } else { t.fg },
        right - left - 4.,
    );
    response
}

/// A small chip-colored label; clickable when used as an action.
pub(super) fn tag(ui: &mut Ui, icon: Option<&str>, text: &str) -> Response {
    let t = theme(ui.ctx());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(12.), t.fg);
    let lead = if icon.is_some() { 20. } else { 0. };
    let (rect, response) =
        ui.allocate_exact_size(vec2(galley.size().x + lead + 14., 22.), Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), text));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 4, if response.hovered() { t.hover } else { t.chip });
        if let Some(icon) = icon {
            glyph(
                p,
                pos2(rect.left() + 14., rect.center().y),
                icon,
                14.,
                t.fg,
                false,
            );
        }
        p.galley(
            pos2(
                rect.left() + 7. + lead,
                rect.center().y - galley.size().y / 2.,
            ),
            galley,
            t.fg,
        );
    }
    focus_ring(ui, &response);
    response
}

/// A soft S curve between two ports. Control points extend along `horizontal`
/// (or vertical) axis by half the distance between the ends.
pub(super) fn wire(
    p: &Painter,
    from: Pos2,
    to: Pos2,
    horizontal: bool,
    color: Color32,
    zoom: f32,
    dashed: bool,
) {
    let reach = if horizontal {
        vec2((to.x - from.x) / 2., 0.)
    } else {
        vec2(0., (to.y - from.y) / 2.)
    };
    let stroke = Stroke::new((1.5 * zoom).max(1.), color);
    let curve = egui::epaint::CubicBezierShape::from_points_stroke(
        [from, from + reach, to - reach, to],
        false,
        Color32::TRANSPARENT,
        stroke,
    );
    if dashed {
        // egui 0.31 derives the default tolerance from the horizontal span.
        // A vertical dependency would get zero and subdivide without bound.
        let dash = (3. * zoom).max(from.distance(to) / 2048.);
        p.extend(egui::Shape::dashed_line(
            &curve.flatten(Some(0.35)),
            stroke,
            dash,
            4. * zoom,
        ));
    } else {
        p.add(curve);
    }
}

/// A 7 px port dot filled with the canvas color.
pub(super) fn port(p: &Painter, center: Pos2, t: &Theme, color: Color32, zoom: f32) {
    p.circle(
        center,
        3.5 * zoom,
        t.well,
        Stroke::new((1.5 * zoom).max(1.), color),
    );
}

pub(super) fn kind_name(kind: pinode::flow::Kind) -> &'static str {
    use pinode::flow::Kind;
    match kind {
        Kind::Agent => "Agent",
        Kind::Command => "Command",
        Kind::Human => "Human",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

fn facing(a: Rect, b: Rect) -> Side {
    let delta = b.center() - a.center();
    if delta.x.abs() >= a.width() || (delta.y.abs() < a.height() && delta.x.abs() > delta.y.abs()) {
        if delta.x >= 0. {
            Side::Right
        } else {
            Side::Left
        }
    } else if delta.y >= 0. {
        Side::Bottom
    } else {
        Side::Top
    }
}

// Node dependencies. Spread the incident edges in their neighbours' visual
// order so forks remain distinguishable when a card moves from one side of its
// parent to the other.
pub(super) fn draw_connections(
    p: &Painter,
    cards: &[Rect],
    links: &[(usize, usize)],
    selected: Option<usize>,
    theme: &Theme,
    zoom: f32,
) {
    use std::collections::HashMap;
    let mut sides = HashMap::<(usize, Side), Vec<(usize, usize, f32)>>::new();
    let mut ends = vec![[Pos2::ZERO; 2]; links.len()];
    for (edge, &(src, dst)) in links.iter().enumerate() {
        for (end, (node, peer)) in [(src, dst), (dst, src)].into_iter().enumerate() {
            let side = facing(cards[node], cards[peer]);
            let center = cards[peer].center();
            let order = match side {
                Side::Left | Side::Right => center.y,
                _ => center.x,
            };
            sides
                .entry((node, side))
                .or_default()
                .push((edge, end, order));
        }
    }
    for ((node, side), mut group) in sides {
        let r = cards[node];
        group.sort_by(|a, b| a.2.total_cmp(&b.2));
        let slots = (group.len() + 1) as f32;
        for (i, (edge, end, _)) in group.into_iter().enumerate() {
            let f = (i + 1) as f32 / slots;
            ends[edge][end] = match side {
                Side::Right => r.right_top().lerp(r.right_bottom(), f),
                Side::Left => r.left_top().lerp(r.left_bottom(), f),
                Side::Top => r.left_top().lerp(r.right_top(), f),
                Side::Bottom => r.left_bottom().lerp(r.right_bottom(), f),
            };
        }
    }
    for (&[from, to], &(src, dst)) in ends.iter().zip(links) {
        let color = match selected {
            Some(id) if id == src => theme.accent,
            Some(id) if id != dst => theme.branch.gamma_multiply(0.44),
            _ => theme.branch,
        };
        let horizontal = matches!(facing(cards[src], cards[dst]), Side::Left | Side::Right);
        wire(p, from, to, horizontal, color, zoom, true);
        let direction = match facing(cards[dst], cards[src]) {
            Side::Left => Vec2::RIGHT,
            Side::Right => Vec2::LEFT,
            Side::Top => Vec2::DOWN,
            Side::Bottom => Vec2::UP,
        };
        let tip = to - direction * zoom;
        let base = tip - direction * (8. * zoom);
        let wing = direction.rot90() * (4. * zoom);
        p.add(egui::Shape::convex_polygon(
            vec![tip, base + wing, base - wing],
            color,
            Stroke::NONE,
        ));
    }
}
