//! Reads back what the window just drew: its text and the controls on it.

use super::egui::{self, Id, LayerId, Pos2, Rect, Shape, accesskit};
use accesskit::{Role, Toggled};
use weft::view_control::Element;

/// Controls taller than this are areas, not things named by the text in them.
const NAMED_HEIGHT: f32 = 100.;

pub(super) struct Item {
    pub element: Element,
    pub widget: Option<Id>,
    pub rect: Rect,
}

/// The text a shape writes, and where.
pub(super) fn texts(shape: &Shape, out: &mut Vec<(String, Rect)>) {
    match shape {
        Shape::Text(t) => out.push((
            t.galley.text().to_owned(),
            t.galley.rect.translate(t.pos.to_vec2()),
        )),
        Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, out)),
        _ => {}
    }
}

/// Icons are glyphs from the private use area, which say nothing when read.
fn readable(text: &str) -> String {
    text.chars()
        .filter(|c| !('\u{e000}'..='\u{f8ff}').contains(c))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Whether nothing above `layer` covers this point.
fn uncovered(ctx: &egui::Context, layer: LayerId, at: Pos2) -> bool {
    ctx.layer_id_at(at)
        .is_none_or(|top| top == layer || top.order < layer.order)
}

struct Control {
    id: Id,
    layer: LayerId,
    rect: Rect,
    kind: &'static str,
    label: String,
    value: Option<String>,
    disabled: bool,
    inside: Vec<String>,
}

/// Call at the end of a frame, when everything has been drawn.
pub(super) fn collect(ctx: &egui::Context) -> Vec<Item> {
    let widgets: Vec<egui::WidgetRect> = ctx.viewport(|v| {
        v.this_pass
            .widgets
            .layers()
            .flat_map(|(_, rects)| rects.iter().copied())
            .collect()
    });
    let mut layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().collect());
    layers.push(LayerId::background());
    layers.extend(widgets.iter().map(|w| w.layer_id));
    layers.sort_by_key(|layer| (layer.order, layer.id.value()));
    layers.dedup();

    let mut controls = Vec::new();
    for w in &widgets {
        if !(w.sense.senses_click() || w.sense.senses_drag())
            || !w.interact_rect.is_positive()
            || !uncovered(ctx, w.layer_id, w.interact_rect.center())
        {
            continue;
        }
        let (role, label, value, toggled) = ctx
            .accesskit_node_builder(w.id, |node| {
                (
                    node.role(),
                    node.label().map(readable),
                    node.value().map(readable),
                    node.toggled(),
                )
            })
            .unwrap_or((Role::Unknown, None, None, None));
        let kind = match role {
            Role::Button => "button",
            Role::CheckBox => "checkbox",
            Role::RadioButton => "radio",
            Role::TextInput | Role::MultilineTextInput => "textbox",
            Role::ComboBox => "combobox",
            Role::Link => "link",
            Role::Slider => "slider",
            Role::SpinButton => "number",
            Role::Label => "text",
            _ => "area",
        };
        let (label, value) = match role {
            Role::Label => (value, None),
            Role::CheckBox | Role::RadioButton => (
                label,
                toggled.map(|on| if on == Toggled::True { "on" } else { "off" }.to_owned()),
            ),
            _ => (label, value),
        };
        controls.push(Control {
            id: w.id,
            layer: w.layer_id,
            rect: w.interact_rect,
            kind,
            label: label.unwrap_or_default(),
            value,
            disabled: !w.enabled,
            inside: Vec::new(),
        });
    }

    let mut loose = Vec::new();
    for layer in layers {
        let shapes: Vec<egui::epaint::ClippedShape> = ctx.graphics(|g| {
            g.get(layer)
                .map(|list| list.all_entries().cloned().collect())
                .unwrap_or_default()
        });
        for clipped in shapes {
            let mut found = Vec::new();
            texts(&clipped.shape, &mut found);
            for (text, rect) in found {
                let text = readable(&text);
                let shown = rect.intersect(clipped.clip_rect);
                if text.is_empty() || !shown.is_positive() || !uncovered(ctx, layer, shown.center())
                {
                    continue;
                }
                let owner = controls
                    .iter_mut()
                    .filter(|c| c.layer == layer && c.rect.contains(shown.center()))
                    .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()));
                match owner {
                    Some(c) if c.rect.height() <= NAMED_HEIGHT => c.inside.push(text),
                    _ => loose.push((text, shown)),
                }
            }
        }
    }

    let mut items: Vec<Item> = controls
        .into_iter()
        .map(|c| {
            let mut text = c.label;
            if text.is_empty() {
                let mut inside = c.inside;
                inside.retain(|part| c.value.as_ref() != Some(part));
                text = inside.join(" ");
            }
            item(c.kind, text, c.value, c.disabled, c.rect, Some(c.id))
        })
        .collect();
    for (text, rect) in loose {
        items.push(item("text", text, None, false, rect, None));
    }
    items.sort_by(|a, b| {
        (a.rect.top().round(), a.rect.left())
            .partial_cmp(&(b.rect.top().round(), b.rect.left()))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items.dedup_by(|a, b| {
        a.element.kind == b.element.kind
            && a.element.text == b.element.text
            && a.element.rect == b.element.rect
    });
    for (index, item) in items.iter_mut().enumerate() {
        item.element.id = index + 1;
    }
    items
}

fn item(
    kind: &str,
    text: String,
    value: Option<String>,
    disabled: bool,
    rect: Rect,
    widget: Option<Id>,
) -> Item {
    Item {
        element: Element {
            id: 0,
            kind: kind.into(),
            text,
            value,
            disabled,
            rect: [rect.left(), rect.top(), rect.width(), rect.height()]
                .map(|side| side.round() as i32),
        },
        widget,
        rect,
    }
}
