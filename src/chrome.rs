//! The window's own buttons and edges, in the menu bar instead of a title bar
//! of the system's. macOS keeps its own buttons, in the same row.

use eframe::egui;
use egui::{
    Align2, Color32, CursorIcon, FontId, Pos2, Rect, ResizeDirection, Stroke, StrokeKind,
    ViewportCommand, vec2,
};

/// Whether the app draws the window's buttons. macOS draws its own.
pub const OWN_BUTTONS: bool = !cfg!(target_os = "macos");
/// Room at the left of the menu bar for the buttons of macOS.
pub const MAC_BUTTONS: f32 = 72.0;
/// The height of the menu bar.
pub const HEIGHT: f32 = 32.0;
/// How near the window's edge the pointer resizes it.
const EDGE: f32 = 5.0;

#[derive(Clone, Copy)]
enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

/// The rest of the menu bar: `title`, and the window's buttons at the right
/// end. The empty part moves the window, and a double click on it maximizes it.
pub fn bar(ui: &mut egui::Ui, title: &str) {
    let ctx = ui.ctx().clone();
    let maximized = maximized(&ctx);
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    ui.with_layout(layout, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if OWN_BUTTONS {
            if button(ui, Glyph::Close, "Close") {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            let (glyph, tip) = if maximized {
                (Glyph::Restore, "Restore")
            } else {
                (Glyph::Maximize, "Maximize")
            };
            if button(ui, glyph, tip) {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            }
            if button(ui, Glyph::Minimize, "Minimize") {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }
        }
        let rest = ui.available_rect_before_wrap();
        let sense = egui::Sense::click_and_drag();
        let empty = ui.interact(rest, ui.unique_id().with("move window"), sense);
        if empty.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if empty.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        ui.painter_at(rest).text(
            rest.center(),
            Align2::CENTER_CENTER,
            title,
            FontId::proportional(13.0),
            ui.visuals().weak_text_color(),
        );
    });
}

/// One of the window's buttons. Returns whether it was clicked.
fn button(ui: &mut egui::Ui, glyph: Glyph, tip: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(44.0, HEIGHT), egui::Sense::click());
    let close = matches!(glyph, Glyph::Close);
    let hovered = response.hovered();
    if hovered {
        let fill = if close {
            Color32::from_rgb(196, 43, 28)
        } else {
            ui.visuals().widgets.hovered.weak_bg_fill
        };
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    let color = if close && hovered {
        Color32::WHITE
    } else {
        ui.visuals().text_color()
    };
    let stroke = Stroke::new(1.0, color);
    let painter = ui.painter();
    let c = rect.center();
    let square = |at: Pos2, half: f32| Rect::from_center_size(at, vec2(2.0, 2.0) * half);
    match glyph {
        Glyph::Minimize => {
            painter.line_segment([c + vec2(-5.0, 0.0), c + vec2(5.0, 0.0)], stroke);
        }
        Glyph::Maximize => {
            painter.rect_stroke(square(c, 5.0), 0.0, stroke, StrokeKind::Inside);
        }
        Glyph::Restore => {
            let front = square(c + vec2(-1.5, 1.5), 4.0);
            painter.rect_stroke(front, 0.0, stroke, StrokeKind::Inside);
            // The window behind it.
            let corner = c + vec2(5.5, -5.5);
            painter.line_segment([c + vec2(-2.0, -5.5), corner], stroke);
            painter.line_segment([corner, c + vec2(5.5, 2.0)], stroke);
        }
        Glyph::Close => {
            painter.line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], stroke);
            painter.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], stroke);
        }
    }
    response.on_hover_text(tip).clicked()
}

/// The window's edges resize it, as a frame of the system's would, and a thin
/// line shows where they are.
pub fn edges(ctx: &egui::Context) {
    if !OWN_BUTTONS || maximized(ctx) {
        return;
    }
    let rect = ctx.viewport_rect();
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("window border"));
    let line = ctx.global_style().visuals.window_stroke;
    ctx.layer_painter(layer)
        .rect_stroke(rect, 0.0, line, StrokeKind::Inside);
    let Some(at) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let left = at.x < rect.min.x + EDGE;
    let right = at.x > rect.max.x - EDGE;
    let top = at.y < rect.min.y + EDGE;
    let bottom = at.y > rect.max.y - EDGE;
    let (side, cursor) = match (left, right, top, bottom) {
        (true, _, true, _) => (ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest),
        (_, true, true, _) => (ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast),
        (true, _, _, true) => (ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest),
        (_, true, _, true) => (ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast),
        (true, ..) => (ResizeDirection::West, CursorIcon::ResizeWest),
        (_, true, ..) => (ResizeDirection::East, CursorIcon::ResizeEast),
        (_, _, true, _) => (ResizeDirection::North, CursorIcon::ResizeNorth),
        (.., true) => (ResizeDirection::South, CursorIcon::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(side));
    }
}
