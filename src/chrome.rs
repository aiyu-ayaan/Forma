//! Shared window chrome: custom Discord-style title bar and borderless resize/drag handling.

use crate::app::{CARD, LINE, PANEL, QUIET};
use eframe::egui::{
    self, Align, Color32, CursorIcon, Frame, Layout, Margin, Rect, ResizeDirection, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand, pos2, vec2,
};

pub const TITLEBAR_HEIGHT: f32 = 34.0;
const BUTTON_WIDTH: f32 = 46.0;
const CLOSE_HOVER: Color32 = Color32::from_rgb(0xD8, 0x3C, 0x3E);
const CLOSE_ACTIVE: Color32 = Color32::from_rgb(0xB6, 0x2E, 0x30);

#[derive(Clone, Copy)]
enum WindowButton {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Lets a borderless window move by dragging and resize from its edges and corners.
pub fn frame_controls(ui: &mut Ui, all: Rect, maximized: bool) {
    if maximized {
        return;
    }
    const EDGE: f32 = 5.0;
    let r = ui.interact(all, ui.scope_id().with("move"), Sense::click_and_drag());
    let Some(p) = r.interact_pointer_pos().or(r.hover_pos()) else { return };
    let (w, e) = (p.x < all.left() + EDGE, p.x > all.right() - EDGE);
    let (n, s) = (p.y < all.top() + EDGE, p.y > all.bottom() - EDGE);
    let edge = match (n, s, w, e) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest)),
        (true, _, _, true) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast)),
        (_, true, true, _) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast)),
        (true, ..) => Some((ResizeDirection::North, CursorIcon::ResizeNorth)),
        (_, true, ..) => Some((ResizeDirection::South, CursorIcon::ResizeSouth)),
        (_, _, true, _) => Some((ResizeDirection::West, CursorIcon::ResizeWest)),
        (_, _, _, true) => Some((ResizeDirection::East, CursorIcon::ResizeEast)),
        _ => None,
    };
    if let Some((_, cursor)) = edge {
        ui.ctx().set_cursor_icon(cursor);
    }
    match edge {
        Some((d, _)) if r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) => {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(d));
        }
        // Not at the press: the desktop then takes the mouse, and a button would never see its release.
        None if r.drag_started() => ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag),
        _ => {}
    }
}

/// Draws a 1 px border around an unmaximized borderless window.
pub fn window_border(ctx: &egui::Context, maximized: bool) {
    if maximized {
        return;
    }
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("window_border"));
    ctx.layer_painter(layer).rect_stroke(ctx.content_rect(), 0, Stroke::new(1.0, LINE), StrokeKind::Inside);
}

/// Draws the custom title bar with app mark, title, drag/double-click area, and window buttons.
/// Returns `true` if the Close button was clicked.
pub fn titlebar(ui: &mut Ui, icon: Option<&egui::TextureHandle>, title: &str, can_maximize: bool) -> bool {
    let mut closed = false;
    let maximized = ui.input(|i| i.viewport().maximized == Some(true));

    egui::Panel::top("titlebar")
        .exact_size(TITLEBAR_HEIGHT)
        .resizable(false)
        .frame(Frame::new().fill(PANEL).inner_margin(Margin::ZERO))
        .show(ui, |ui| {
            let full = ui.max_rect();
            ui.painter().hline(full.x_range(), full.bottom() - 0.5, Stroke::new(1.0, LINE));

            let buttons_width = BUTTON_WIDTH * if can_maximize { 3.0 } else { 2.0 };
            let drag_rect =
                Rect::from_min_max(full.min, pos2((full.right() - buttons_width).max(full.left()), full.bottom()));
            let drag = ui.interact(drag_rect, ui.scope_id().with("titlebar_drag"), Sense::click_and_drag());
            if can_maximize && drag.double_clicked() {
                ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() && !maximized {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }

            ui.horizontal_centered(|ui| {
                ui.set_height(TITLEBAR_HEIGHT);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                ui.add_space(12.0);
                if let Some(tex) = icon {
                    ui.image((tex.id(), Vec2::splat(16.0)));
                    ui.add_space(8.0);
                }
                ui.label(RichText::new(title).size(12.5).color(QUIET).strong());

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if window_button(ui, WindowButton::Close, "Close", PANEL).clicked() {
                        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                        closed = true;
                    }
                    if can_maximize {
                        let (kind, label) = if maximized {
                            (WindowButton::Restore, "Restore")
                        } else {
                            (WindowButton::Maximize, "Maximize")
                        };
                        if window_button(ui, kind, label, PANEL).clicked() {
                            ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                        }
                    }
                    if window_button(ui, WindowButton::Minimize, "Minimize", PANEL).clicked() {
                        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                });
            });
        });

    closed
}

fn window_button(ui: &mut Ui, kind: WindowButton, name: &str, bar_bg: Color32) -> egui::Response {
    // Takes drags as well, so dragging on a button does not move the window.
    let (rect, r) = ui.allocate_exact_size(vec2(BUTTON_WIDTH, TITLEBAR_HEIGHT), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));

    let is_close = matches!(kind, WindowButton::Close);
    let active = r.is_pointer_button_down_on();
    let hovered = r.hovered() || r.has_focus();

    let (fill, fg) = match (is_close, active, hovered) {
        (true, true, _) => (CLOSE_ACTIVE, Color32::WHITE),
        (true, false, true) => (CLOSE_HOVER, Color32::WHITE),
        (false, true, _) => (LINE, Color32::WHITE),
        (false, false, true) => (CARD, Color32::WHITE),
        _ => (Color32::TRANSPARENT, QUIET),
    };

    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 0, fill);
    }

    let bg = if fill != Color32::TRANSPARENT { fill } else { bar_bg };
    draw_button_icon(ui.painter(), rect.center(), kind, fg, bg);
    r.on_hover_text(name)
}

fn draw_button_icon(painter: &egui::Painter, center: egui::Pos2, kind: WindowButton, color: Color32, bg: Color32) {
    let stroke = Stroke::new(1.35, color);
    match kind {
        WindowButton::Minimize => {
            painter.line_segment([pos2(center.x - 5.0, center.y + 0.5), pos2(center.x + 5.0, center.y + 0.5)], stroke);
        }
        WindowButton::Maximize => {
            let box_rect = Rect::from_center_size(center, Vec2::splat(10.0));
            painter.rect_stroke(box_rect, 1.0, stroke, StrokeKind::Middle);
        }
        WindowButton::Restore => {
            let back = Rect::from_center_size(center + vec2(1.5, -1.5), Vec2::splat(8.0));
            let front = Rect::from_center_size(center + vec2(-1.5, 1.5), Vec2::splat(8.0));
            painter.rect_stroke(back, 1.0, stroke, StrokeKind::Middle);
            painter.rect_filled(front, 1.0, bg);
            painter.rect_stroke(front, 1.0, stroke, StrokeKind::Middle);
        }
        WindowButton::Close => {
            let d = 4.5;
            let close_stroke = Stroke::new(1.5, color);
            painter.line_segment([pos2(center.x - d, center.y - d), pos2(center.x + d, center.y + d)], close_stroke);
            painter.line_segment([pos2(center.x + d, center.y - d), pos2(center.x - d, center.y + d)], close_stroke);
        }
    }
}
