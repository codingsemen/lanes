//! Lanes-specific widgets and painted icons (no icon font needed).

use super::theme::*;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Mesh, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2,
};

/// The Lanes mark: three lanes receding to a vanishing point (a road ahead), violet → cyan.
/// Same geometry as tools/make_icons.py.
pub fn paint_logo(painter: &egui::Painter, rect: Rect) {
    const LANES: [((f32, f32), (f32, f32)); 3] =
        [((0.04, 0.30), (0.33, 0.41)), ((0.37, 0.63), (0.455, 0.545)), ((0.70, 0.96), (0.59, 0.67))];
    const BOTTOM: f32 = 0.92;
    const TOP: f32 = 0.08;
    let s = rect.width().min(rect.height());
    let o = rect.center() - vec2(s, s) * 0.5;
    let p = |x: f32, y: f32| o + vec2(x * s, y * s);
    let mut mesh = Mesh::default();
    for ((bx0, bx1), (tx0, tx1)) in LANES {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(p(bx0, BOTTOM), ACCENT);
        mesh.colored_vertex(p(bx1, BOTTOM), ACCENT);
        mesh.colored_vertex(p(tx1, TOP), ACCENT_2);
        mesh.colored_vertex(p(tx0, TOP), ACCENT_2);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(Shape::mesh(mesh));
}

/// Logo + wordmark.
pub fn brand(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
    paint_logo(ui.painter(), rect);
    ui.add_space(2.0);
    ui.label(egui::RichText::new(lanes_core::brand::NAME).font(semibold(21.0)).color(TEXT));
}

/// A monitor glyph with the given accent.
pub fn paint_monitor(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let screen = Rect::from_center_size(c - vec2(0.0, s * 0.08), vec2(s * 0.78, s * 0.5));
    painter.rect_stroke(screen, CornerRadius::same(3), Stroke::new(2.0, color), StrokeKind::Inside);
    let foot_y = screen.bottom() + s * 0.13;
    painter.line_segment([pos2(c.x, screen.bottom()), pos2(c.x, foot_y)], Stroke::new(2.0, color));
    painter.line_segment([pos2(c.x - s * 0.16, foot_y), pos2(c.x + s * 0.16, foot_y)], Stroke::new(2.0, color));
    // three tiny lanes inside the screen
    for i in 0..3 {
        let x = screen.left() + screen.width() * (0.28 + i as f32 * 0.22);
        let top = screen.bottom() - screen.height() * (0.35 + i as f32 * 0.17);
        painter.line_segment(
            [pos2(x, screen.bottom() - 4.0), pos2(x + 3.0, top)],
            Stroke::new(2.0, color.gamma_multiply(0.8)),
        );
    }
}

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Small rounded label like `Paired`.
pub fn chip(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(egui::RichText::new(text).font(semibold(11.5)).color(color)));
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(egui::Margin::same(18))
        .show(ui, add)
        .inner
}

pub fn section_title(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(egui::RichText::new(title).font(semibold(17.0)).color(TEXT));
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).size(13.0).color(MUTED));
    }
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).font(semibold(14.0)).color(TEXT))
            .fill(SURFACE_2)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(RADIUS_SM))
            .min_size(vec2(0.0, 36.0)),
    )
}

pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).font(semibold(14.0)).color(Color32::WHITE))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(RADIUS_SM))
            .min_size(vec2(0.0, 36.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Read-only text in a dark box with a Copy button that confirms for a moment.
pub fn copy_field(ui: &mut Ui, text: &str, size: f32) {
    let id = egui::Id::unique(("lanes-copy", text));
    let copied_at: Option<f64> = ui.data(|d| d.get_temp(id));
    let now = ui.input(|i| i.time);
    let copied = copied_at.is_some_and(|t| now - t < 1.6);
    egui::Frame::new()
        .fill(BG)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS_SM))
        .inner_margin(egui::Margin { left: 12, right: 6, top: 6, bottom: 6 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let button_w = 84.0;
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width() - button_w - 8.0, 30.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let t = egui::RichText::new(text).font(egui::FontId::monospace(size)).color(TEXT);
                        ui.add(egui::Label::new(t).wrap().selectable(true));
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, fill) = if copied { ("Copied", SUCCESS) } else { ("Copy", ACCENT) };
                    let b = egui::Button::new(egui::RichText::new(label).font(semibold(13.0)).color(Color32::WHITE))
                        .fill(fill)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(button_w, 30.0));
                    if ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.ctx().copy_text(text.to_string());
                        ui.data_mut(|d| d.insert_temp(id, now));
                    }
                });
            });
        });
    if copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
    }
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).font(semibold(14.0)).color(DANGER))
            .fill(DANGER.gamma_multiply(0.10))
            .stroke(Stroke::new(1.0, DANGER.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(RADIUS_SM))
            .min_size(vec2(0.0, 36.0)),
    )
}

/// iOS-style switch. Returns true if toggled.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(42.0, 24.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let bg = mix(SURFACE_3, ACCENT, t);
    ui.painter().rect_filled(rect, CornerRadius::same(255), bg);
    if !*on {
        ui.painter().rect_stroke(rect, CornerRadius::same(255), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    }
    let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 8.5, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Segmented control for 1..=n. Returns the clicked value.
pub fn segmented(ui: &mut Ui, current: u8, n: u8) -> Option<u8> {
    let mut picked = None;
    let seg = vec2(44.0, 32.0);
    let total = vec2(seg.x * n as f32 + 6.0, seg.y + 6.0);
    let (outer, _) = ui.allocate_exact_size(total, Sense::hover());
    ui.painter().rect_filled(outer, CornerRadius::same(10), SURFACE_2);
    ui.painter().rect_stroke(outer, CornerRadius::same(10), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    for i in 1..=n {
        let r = Rect::from_min_size(outer.min + vec2(3.0 + seg.x * (i - 1) as f32, 3.0), seg);
        let resp = ui.interact(r, ui.scope_id().with(("seg", i)), Sense::click());
        let selected = i == current;
        if selected {
            ui.painter().rect_filled(r, CornerRadius::same(8), ACCENT);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(8), SURFACE_3);
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            i.to_string(),
            semibold(15.0),
            if selected { Color32::WHITE } else { MUTED },
        );
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !selected {
            picked = Some(i);
        }
    }
    picked
}

/// Pulsing rings for the "searching" empty state.
pub fn radar(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let c = rect.center();
    let t = ui.input(|i| i.time) as f32;
    for k in 0..3 {
        let phase = ((t * 0.5 + k as f32 / 3.0) % 1.0).clamp(0.0, 1.0);
        let r = 14.0 + phase * (size * 0.5 - 14.0);
        let alpha = (1.0 - phase) * 0.55;
        ui.painter().circle_stroke(c, r, Stroke::new(1.5, mix(ACCENT, ACCENT_2, phase).gamma_multiply(alpha)));
    }
    ui.painter().circle_filled(c, 14.0, SURFACE_2);
    paint_logo(ui.painter(), Rect::from_center_size(c, vec2(18.0, 18.0)));
    ui.ctx().request_repaint();
}

/// Big pairing code with the gradient.
pub fn code(ui: &mut Ui, code: u32) {
    let text = lanes_engine::trust::format_code(code);
    let galley = ui.painter().layout_no_wrap(text.clone(), semibold(40.0), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(0.0, 4.0), Sense::hover());
    // Per-character gradient.
    let mut x = rect.left();
    let n = text.chars().count().max(1) as f32;
    for (i, ch) in text.chars().enumerate() {
        let g = ui.painter().layout_no_wrap(ch.to_string(), semibold(40.0), mix(ACCENT, ACCENT_2, i as f32 / n));
        let w = g.size().x;
        ui.painter().galley(Pos2::new(x, rect.top()), g, Color32::WHITE);
        x += w;
    }
}

/// Spinner in accent color.
pub fn spinner(ui: &mut Ui) {
    ui.add(egui::Spinner::new().size(18.0).color(ACCENT_2));
}

pub fn muted(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into()).color(MUTED)
}

pub fn strong(text: impl Into<String>, size: f32) -> egui::RichText {
    egui::RichText::new(text.into()).font(semibold(size)).color(TEXT)
}
