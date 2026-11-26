//! Lanes design tokens: colors, type, spacing, and the egui style built from them.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle,
    Visuals,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0B, 0x0E, 0x14);
pub const SURFACE: Color32 = Color32::from_rgb(0x12, 0x17, 0x22);
pub const SURFACE_2: Color32 = Color32::from_rgb(0x1A, 0x21, 0x30);
pub const SURFACE_3: Color32 = Color32::from_rgb(0x23, 0x2B, 0x3B);
pub const BORDER: Color32 = Color32::from_rgb(0x27, 0x30, 0x43);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEC, 0xF3);
pub const MUTED: Color32 = Color32::from_rgb(0x8A, 0x94, 0xA7);
pub const FAINT: Color32 = Color32::from_rgb(0x5B, 0x65, 0x78);
pub const ACCENT: Color32 = Color32::from_rgb(0x7C, 0x5C, 0xFF);
pub const ACCENT_2: Color32 = Color32::from_rgb(0x22, 0xD3, 0xEE);
pub const SUCCESS: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const WARNING: Color32 = Color32::from_rgb(0xFB, 0xBF, 0x24);
pub const DANGER: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

pub const RADIUS: u8 = 12;
pub const RADIUS_SM: u8 = 8;

pub const SEMIBOLD: &str = "semibold";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Blend `a` towards `b` by `t` (0..=1).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/Inter-Regular.otf"))),
    );
    fonts.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/Inter-SemiBold.otf"))),
    );
    let fallbacks: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut prop = vec!["inter".to_string()];
    prop.extend(fallbacks.iter().cloned());
    let mut semi = vec!["inter-semibold".to_string()];
    semi.extend(fallbacks);
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semi);
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, semibold(22.0)),
            (TextStyle::Body, regular(14.0)),
            (TextStyle::Button, semibold(14.0)),
            (TextStyle::Small, regular(12.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(10.0, 8.0);
        s.button_padding = egui::vec2(14.0, 8.0);
        s.interact_size.y = 34.0;
        s.window_margin = Margin::same(20);
        s.menu_margin = Margin::same(6);
        style.visuals = visuals();
    });
}

fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(16);
    v.window_shadow = Shadow { offset: [0, 12], blur: 40, spread: 0, color: Color32::from_black_alpha(140) };
    v.popup_shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(120) };
    v.menu_corner_radius = CornerRadius::same(RADIUS_SM);
    v.extreme_bg_color = Color32::from_rgb(0x0E, 0x12, 0x1A);
    v.faint_bg_color = SURFACE_2;
    v.override_text_color = None;
    v.hyperlink_color = ACCENT_2;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, ACCENT);

    let w = &mut v.widgets;
    let r = CornerRadius::same(RADIUS_SM);
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;
    for (state, fill, stroke) in [
        (&mut w.inactive, SURFACE_2, BORDER),
        (&mut w.hovered, SURFACE_3, mix(BORDER, ACCENT, 0.4)),
        (&mut w.active, mix(SURFACE_3, ACCENT, 0.25), ACCENT),
        (&mut w.open, SURFACE_3, BORDER),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, stroke);
        state.fg_stroke = Stroke::new(1.0, TEXT);
        state.corner_radius = r;
        state.expansion = 0.0;
    }
    v
}
