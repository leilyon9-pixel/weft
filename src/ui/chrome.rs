use super::view_control::automated;
use super::{CLOSE_HOVER, CLOSE_HOVER_FG, TITLE_HEIGHT, glyph, icon, theme};
use eframe::egui::{
    self, CursorIcon, Rect, ResizeDirection as D, Sense, ViewportCommand as Cmd, vec2,
};

pub(super) fn round_window(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, value: *const i32, size: u32) -> i32;
    }
    if let Ok(handle) = cc.window_handle()
        && let RawWindowHandle::Win32(window) = handle.as_raw()
    {
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWCP_ROUND: i32 = 2;
        // The borrowed HWND and the preference are valid for the synchronous DWM call.
        unsafe {
            DwmSetWindowAttribute(
                window.hwnd.get(),
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &DWMWCP_ROUND,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

pub(super) fn controls(ui: &mut egui::Ui) {
    let t = theme(ui.ctx());
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.;
        for (label, symbol, cmd) in [
            ("关闭", icon::X, Cmd::Close),
            (
                "最大化或还原",
                if maximized { icon::COPY } else { icon::SQUARE },
                Cmd::Maximized(!maximized),
            ),
            ("最小化", icon::MINUS, Cmd::Minimized(true)),
        ] {
            let (r, response) = ui.allocate_exact_size(vec2(46., TITLE_HEIGHT), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
            });
            let close = label == "关闭";
            let color = if response.hovered() {
                ui.painter()
                    .rect_filled(r, 0, if close { CLOSE_HOVER } else { t.hover });
                if close { CLOSE_HOVER_FG } else { t.strong }
            } else {
                t.fg
            };
            glyph(ui.painter(), r.center(), symbol, 14., color, false);
            // Maximising or minimising would move the real focus.
            if response.on_hover_text(label).clicked()
                && (cmd == Cmd::Close || !automated(ui.ctx()))
            {
                ui.ctx().send_viewport_cmd(cmd);
            }
        }
    });
}

pub(super) fn drag_region(ui: &mut egui::Ui) {
    drag_rect(ui, ui.available_rect_before_wrap());
}
pub(super) fn drag_rect(ui: &mut egui::Ui, r: Rect) {
    if !r.is_positive() {
        return;
    }
    let resp = ui.interact(r, ui.id().with("title_drag"), Sense::click_and_drag());
    // A window drag would follow the real mouse.
    if automated(ui.ctx()) {
    } else if resp.double_clicked() {
        ui.ctx().send_viewport_cmd(Cmd::Maximized(
            !ui.input(|i| i.viewport().maximized.unwrap_or(false)),
        ));
    } else if resp.drag_started() {
        ui.ctx().send_viewport_cmd(Cmd::StartDrag);
    }
}

pub(super) fn resize_border(ctx: &egui::Context) {
    let Some((p, r, pressed)) = ctx.input(|i| {
        Some((
            i.pointer.hover_pos()?,
            i.screen_rect(),
            i.pointer.primary_pressed(),
        ))
    }) else {
        return;
    };
    if automated(ctx) || ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let x = if p.x < r.left() + 5. {
        -1
    } else if p.x > r.right() - 5. {
        1
    } else {
        0
    };
    let y = if p.y < r.top() + 5. {
        -1
    } else if p.y > r.bottom() - 5. {
        1
    } else {
        0
    };
    let (direction, cursor) = match (x, y) {
        (-1, -1) => (D::NorthWest, CursorIcon::ResizeNwSe),
        (1, 1) => (D::SouthEast, CursorIcon::ResizeNwSe),
        (1, -1) => (D::NorthEast, CursorIcon::ResizeNeSw),
        (-1, 1) => (D::SouthWest, CursorIcon::ResizeNeSw),
        (-1, 0) => (D::West, CursorIcon::ResizeHorizontal),
        (1, 0) => (D::East, CursorIcon::ResizeHorizontal),
        (0, -1) => (D::North, CursorIcon::ResizeVertical),
        (0, 1) => (D::South, CursorIcon::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if pressed {
        ctx.send_viewport_cmd(Cmd::BeginResize(direction));
    }
}
