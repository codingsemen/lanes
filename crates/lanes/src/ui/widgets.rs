//! Lanes-specific widgets and painted marks (no icon font needed), in the "Signal" look:
//! square, hairline, mono labels.

use super::theme::*;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

/// The Lanes mark: three bars of different heights, the last one orange.
pub fn paint_logo(painter: &egui::Painter, rect: Rect) {
    let s = rect.width().min(rect.height());
    let o = rect.center() - vec2(s, s) * 0.5;
    let bar = |x: f32, top: f32, color: Color32| {
        painter.rect_filled(
            Rect::from_min_max(o + vec2(x * s, top * s), o + vec2((x + 0.18) * s, s)),
            CornerRadius::ZERO,
            color,
        )
    };
    bar(0.04, 0.14, TEXT);
    bar(0.41, 0.0, TEXT);
    bar(0.78, 0.26, ACCENT);
}

/// Logo + wordmark.
pub fn brand(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 16.0), Sense::hover());
    paint_logo(ui.painter(), rect);
    ui.add_space(2.0);
    ui.label(RichText::new("LANES").font(mono_semibold(13.0)).extra_letter_spacing(2.6).color(TEXT));
}

/// A monitor outline with the given color.
pub fn paint_monitor(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let screen = Rect::from_center_size(c - vec2(0.0, s * 0.08), vec2(s * 0.8, s * 0.52));
    painter.rect_stroke(screen, CornerRadius::ZERO, Stroke::new(1.5, color), StrokeKind::Inside);
    let foot_y = screen.bottom() + s * 0.14;
    painter.line_segment([pos2(c.x, screen.bottom()), pos2(c.x, foot_y)], Stroke::new(1.5, color));
    painter.line_segment([pos2(c.x - s * 0.18, foot_y), pos2(c.x + s * 0.18, foot_y)], Stroke::new(1.5, color));
}

/// A square status light.
pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(rect.center(), vec2(8.0, 8.0)), CornerRadius::ZERO, color);
}

/// An empty square light (off).
pub fn dot_off(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
    ui.painter().rect_stroke(
        Rect::from_center_size(rect.center(), vec2(8.0, 8.0)),
        CornerRadius::ZERO,
        Stroke::new(1.0, BORDER_STRONG),
        StrokeKind::Inside,
    );
}

/// Small mono tag like `PAIRED`.
pub fn chip(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text.to_uppercase()).font(mono(11.0)).extra_letter_spacing(0.8).color(color))
        });
}

/// A bordered box on the background.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .stroke(Stroke::new(1.0, BORDER))
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, add)
        .inner
}

/// A small upper-case mono label (section names, column heads).
pub fn label(text: impl Into<String>) -> RichText {
    RichText::new(text.into().to_uppercase()).font(mono(11.0)).extra_letter_spacing(1.1).color(MUTED)
}

/// A card's title: a mono label with a little room below.
pub fn section_title(ui: &mut Ui, title: &str) {
    ui.label(label(title));
    ui.add_space(2.0);
}

/// The look of a button; hover and press states are derived from it.
#[derive(Clone, Copy)]
pub struct ButtonStyle {
    pub fill: Color32,
    pub border: Color32,
    pub text: Color32,
}

pub const SECONDARY: ButtonStyle = ButtonStyle { fill: BG, border: BORDER, text: TEXT };
pub const PRIMARY: ButtonStyle = ButtonStyle { fill: ACCENT, border: ACCENT, text: BG };
pub const DANGER_STYLE: ButtonStyle = ButtonStyle { fill: BG, border: ACCENT, text: ACCENT_2 };
/// Looks disabled and doesn't react.
pub const MUTED_STYLE: ButtonStyle = ButtonStyle { fill: SURFACE_2, border: SURFACE_2, text: FAINT };

fn styled(ui: &mut Ui, style: ButtonStyle) {
    let interactive = style.text != FAINT;
    let w = &mut ui.visuals_mut().widgets;
    let hover_fill = if style.fill == BG { SURFACE_2 } else { mix(style.fill, Color32::WHITE, 0.12) };
    let press_fill = if style.fill == BG { SURFACE_3 } else { mix(style.fill, Color32::BLACK, 0.15) };
    let hover_border = if style.border == BORDER { BORDER_STRONG } else { mix(style.border, Color32::WHITE, 0.2) };
    for (state, fill, border) in [
        (&mut w.inactive, style.fill, style.border),
        (
            &mut w.hovered,
            if interactive { hover_fill } else { style.fill },
            if interactive { hover_border } else { style.border },
        ),
        (&mut w.active, if interactive { press_fill } else { style.fill }, style.border),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, border);
        state.corner_radius = CornerRadius::ZERO;
        state.expansion = 0.0;
    }
}

/// A button of a given size; its text is upper-case mono.
pub fn styled_button(ui: &mut Ui, text: &str, style: ButtonStyle, size: egui::Vec2, font_size: f32) -> Response {
    let interactive = style.text != FAINT;
    ui.scope(|ui| {
        styled(ui, style);
        let text = RichText::new(text.to_uppercase())
            .font(mono_semibold(font_size))
            .extra_letter_spacing(1.2)
            .color(style.text);
        let r = ui.add_sized(size.max(vec2(0.0, 0.0)), egui::Button::new(text).min_size(size));
        if interactive { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }
    })
    .inner
}

/// A plain button sized to its text.
fn text_button(ui: &mut Ui, text: &str, style: ButtonStyle) -> Response {
    ui.scope(|ui| {
        styled(ui, style);
        let text = RichText::new(text.to_uppercase()).font(mono(12.0)).extra_letter_spacing(0.9).color(style.text);
        ui.add(egui::Button::new(text).min_size(vec2(0.0, 32.0))).on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    text_button(ui, text, SECONDARY)
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    text_button(ui, text, DANGER_STYLE)
}

/// A square switch. Returns its response (changed when flipped).
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(38.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let p = ui.painter();
    if *on {
        p.rect_filled(rect, CornerRadius::ZERO, ACCENT);
    } else {
        let border = if resp.hovered() { BORDER_STRONG } else { mix(BORDER, BORDER_STRONG, 0.4) };
        p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, border), StrokeKind::Inside);
    }
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, t);
    let knob = Rect::from_center_size(pos2(x, rect.center().y), vec2(12.0, 12.0));
    p.rect_filled(knob, CornerRadius::ZERO, if *on { BG } else { TEXT_2 });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Segmented control for 1..=n. Returns the clicked value.
pub fn segmented(ui: &mut Ui, current: u8, n: u8) -> Option<u8> {
    let labels: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    pills(ui, &refs, current.saturating_sub(1) as usize).map(|i| i as u8 + 1)
}

/// "Looking for other PCs": a slow scanning bar.
pub fn radar(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size * 2.0, 2.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, BORDER);
    let t = (ui.input(|i| i.time) as f32 * 0.5) % 1.0;
    let w = rect.width() * 0.22;
    let x = rect.left() - w + (rect.width() + w) * t;
    let lit = Rect::from_min_max(pos2(x.max(rect.left()), rect.top()), pos2((x + w).min(rect.right()), rect.bottom()));
    ui.painter().rect_filled(lit, CornerRadius::ZERO, ACCENT);
    ui.ctx().request_repaint();
}

/// The pairing code, big and orange.
pub fn code(ui: &mut Ui, code: u32) {
    let text = lanes_engine::trust::format_code(code);
    ui.label(RichText::new(text).font(mono_semibold(40.0)).extra_letter_spacing(4.0).color(ACCENT_2));
}

/// Spinner in accent color.
pub fn spinner(ui: &mut Ui) {
    ui.add(egui::Spinner::new().size(16.0).color(ACCENT_2));
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(MUTED)
}

pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into()).font(semibold(size)).color(TEXT)
}

/// Compact segmented choice (e.g. 1 / 2 / 3). Returns the clicked index.
pub fn pills(ui: &mut Ui, labels: &[&str], selected: usize) -> Option<usize> {
    let mut picked = None;
    let sizes: Vec<egui::Vec2> = labels
        .iter()
        .map(|t| {
            let galley = ui.painter().layout_no_wrap(t.to_string(), mono_semibold(12.5), TEXT);
            vec2((galley.size().x + 18.0).max(30.0), 26.0)
        })
        .collect();
    let total = vec2(sizes.iter().map(|s| s.x).sum::<f32>() + 2.0 * (sizes.len().max(1) - 1) as f32, 26.0);
    egui::Frame::new().stroke(Stroke::new(1.0, BORDER)).inner_margin(egui::Margin::same(2)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        // Left to right even inside a right-to-left row (else the order flips: 3 2 1), in a box
        // just its size.
        ui.allocate_ui_with_layout(total, egui::Layout::left_to_right(egui::Align::Center), |ui| {
            for (i, text) in labels.iter().enumerate() {
                let size = sizes[i];
                let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                let sel = i == selected;
                if sel {
                    ui.painter().rect_filled(r, CornerRadius::ZERO, ACCENT);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::ZERO, SURFACE_3);
                }
                let color = if sel { BG } else { MUTED };
                ui.painter().text(r.center(), Align2::CENTER_CENTER, *text, mono_semibold(12.5), color);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !sel {
                    picked = Some(i);
                }
            }
        });
    });
    picked
}

/// A thin arrow from `a` to `b`.
pub fn paint_arrow(painter: &egui::Painter, a: Pos2, b: Pos2, color: Color32) {
    let s = Stroke::new(1.5, color);
    painter.line_segment([a, b], s);
    let dir = (b - a).normalized();
    let side = vec2(-dir.y, dir.x);
    painter.line_segment([b, b - dir * 6.0 + side * 4.0], s);
    painter.line_segment([b, b - dir * 6.0 - side * 4.0], s);
}
