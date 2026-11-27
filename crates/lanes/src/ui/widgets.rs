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

/// The look of a button; hover and press states are derived from it.
#[derive(Clone, Copy)]
pub struct ButtonStyle {
    pub fill: Color32,
    pub border: Color32,
    pub text: Color32,
}

pub const SECONDARY: ButtonStyle = ButtonStyle { fill: SURFACE_2, border: BORDER, text: TEXT };
pub const PRIMARY: ButtonStyle = ButtonStyle { fill: ACCENT, border: ACCENT, text: Color32::WHITE };
pub const DANGER_STYLE: ButtonStyle = ButtonStyle {
    fill: Color32::from_rgb(0x2A, 0x17, 0x1B),
    border: Color32::from_rgb(0x7A, 0x37, 0x3B),
    text: DANGER,
};
/// Looks disabled and doesn't react.
pub const MUTED_STYLE: ButtonStyle = ButtonStyle { fill: SURFACE_2, border: SURFACE_2, text: FAINT };

/// A button that lights up on hover and darkens while pressed (with a hand cursor).
pub fn styled_button(ui: &mut Ui, text: &str, style: ButtonStyle, size: egui::Vec2, font_size: f32) -> Response {
    let interactive = style.text != FAINT;
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        let lighter = mix(style.fill, Color32::WHITE, 0.10);
        let darker = mix(style.fill, Color32::BLACK, 0.18);
        for (state, fill, border) in [
            (&mut w.inactive, style.fill, style.border),
            (
                &mut w.hovered,
                if interactive { lighter } else { style.fill },
                if interactive { mix(style.border, Color32::WHITE, 0.25) } else { style.border },
            ),
            (&mut w.active, if interactive { darker } else { style.fill }, style.border),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, border);
            state.corner_radius = CornerRadius::same(RADIUS_SM);
            state.expansion = 0.0;
        }
        let button =
            egui::Button::new(egui::RichText::new(text).font(semibold(font_size)).color(style.text)).min_size(size);
        let r = ui.add_sized(size.max(vec2(0.0, 0.0)), button);
        if interactive { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }
    })
    .inner
}

/// A plain button sized to its text.
fn text_button(ui: &mut Ui, text: &str, style: ButtonStyle) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, fill, border) in [
            (&mut w.inactive, style.fill, style.border),
            (&mut w.hovered, mix(style.fill, Color32::WHITE, 0.10), mix(style.border, Color32::WHITE, 0.25)),
            (&mut w.active, mix(style.fill, Color32::BLACK, 0.18), style.border),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, border);
            state.corner_radius = CornerRadius::same(RADIUS_SM);
            state.expansion = 0.0;
        }
        ui.add(
            egui::Button::new(egui::RichText::new(text).font(semibold(14.0)).color(style.text))
                .min_size(vec2(0.0, 36.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    text_button(ui, text, SECONDARY)
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    text_button(ui, text, DANGER_STYLE)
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

/// Compact segmented choice (e.g. 1 / 2 / 3). Returns the clicked index.
pub fn pills(ui: &mut Ui, labels: &[&str], selected: usize) -> Option<usize> {
    let mut picked = None;
    egui::Frame::new()
        .fill(SURFACE_2)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS_SM))
        .inner_margin(egui::Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                for (i, label) in labels.iter().enumerate() {
                    let galley = ui.painter().layout_no_wrap(label.to_string(), semibold(12.5), TEXT);
                    let size = vec2((galley.size().x + 18.0).max(30.0), 24.0);
                    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                    let sel = i == selected;
                    if sel {
                        ui.painter().rect_filled(r, CornerRadius::same(6), ACCENT);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(r, CornerRadius::same(6), SURFACE_3);
                    }
                    let color = if sel { Color32::WHITE } else { MUTED };
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, *label, semibold(12.5), color);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !sel {
                        picked = Some(i);
                    }
                }
            });
        });
    picked
}

/// An arrow pointing right, for "who views whom".
pub fn arrow(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(28.0, 16.0), Sense::hover());
    let (a, b) = (pos2(r.left() + 3.0, r.center().y), pos2(r.right() - 3.0, r.center().y));
    let s = Stroke::new(2.0, color);
    ui.painter().line_segment([a, b], s);
    ui.painter().line_segment([b, b + vec2(-6.0, -5.0)], s);
    ui.painter().line_segment([b, b + vec2(-6.0, 5.0)], s);
}
