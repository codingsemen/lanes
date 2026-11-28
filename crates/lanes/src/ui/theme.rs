//! Lanes design tokens ("Signal": an instrument panel): near-black, hairline borders, square
//! corners, IBM Plex Sans for words and IBM Plex Mono for labels and numbers, one orange accent.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle,
    Visuals,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0E, 0x0F, 0x10);
/// Panels and modals (barely lifted from the background).
pub const SURFACE: Color32 = Color32::from_rgb(0x13, 0x15, 0x17);
/// A selected row, fields, idle controls.
pub const SURFACE_2: Color32 = Color32::from_rgb(0x1B, 0x1E, 0x21);
/// Hover.
pub const SURFACE_3: Color32 = Color32::from_rgb(0x25, 0x29, 0x2D);
/// Hairlines between and around things.
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x2D, 0x31);
/// Outlines that should read as objects (screens, monitors).
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x6B, 0x6F, 0x74);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xE6, 0xE1);
pub const TEXT_2: Color32 = Color32::from_rgb(0xB9, 0xBC, 0xC0);
pub const MUTED: Color32 = Color32::from_rgb(0x8B, 0x8F, 0x94);
/// Disabled and decorative only (too faint for reading).
pub const FAINT: Color32 = Color32::from_rgb(0x5E, 0x62, 0x67);
/// The signal orange: fills (with dark text on top) and outlines.
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x1A);
/// Orange for text and thin lines on the dark background.
pub const ACCENT_2: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x3D);
pub const SUCCESS: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x84);
pub const WARNING: Color32 = Color32::from_rgb(0xFF, 0xB0, 0x20);
pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x6B, 0x6B);

/// Square corners everywhere.
pub const RADIUS: u8 = 0;
pub const RADIUS_SM: u8 = 0;

pub const SEMIBOLD: &str = "semibold";
pub const MONO_SEMIBOLD: &str = "mono-semibold";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

pub fn mono_semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_SEMIBOLD.into()))
}

/// Blend `a` towards `b` by `t` (0..=1).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        ("plex-sans", &include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf")[..]),
        ("plex-sans-semibold", &include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf")[..]),
        ("plex-mono", &include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf")[..]),
        ("plex-mono-semibold", &include_bytes!("../../assets/fonts/IBMPlexMono-SemiBold.ttf")[..]),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    // egui's own fonts stay behind as fallbacks (symbols Plex doesn't have, like ⌘ and ⌥).
    let fallbacks: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let family = |first: &str| std::iter::once(first.to_string()).chain(fallbacks.iter().cloned()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Proportional, family("plex-sans"));
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), family("plex-sans-semibold"));
    fonts.families.insert(FontFamily::Monospace, family("plex-mono"));
    fonts.families.insert(FontFamily::Name(MONO_SEMIBOLD.into()), family("plex-mono-semibold"));
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, semibold(20.0)),
            (TextStyle::Body, regular(14.0)),
            (TextStyle::Button, mono(12.5)),
            (TextStyle::Small, regular(12.0)),
            (TextStyle::Monospace, mono(13.0)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(10.0, 8.0);
        s.button_padding = egui::vec2(12.0, 7.0);
        s.interact_size.y = 32.0;
        s.window_margin = Margin::same(20);
        s.menu_margin = Margin::same(4);
        style.visuals = visuals();
    });
}

fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, BORDER_STRONG);
    v.window_corner_radius = CornerRadius::ZERO;
    v.window_shadow = Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(150) };
    v.popup_shadow = Shadow { offset: [0, 6], blur: 16, spread: 0, color: Color32::from_black_alpha(130) };
    v.menu_corner_radius = CornerRadius::ZERO;
    v.extreme_bg_color = BG;
    v.faint_bg_color = SURFACE_2;
    v.override_text_color = None;
    v.hyperlink_color = ACCENT_2;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, ACCENT);

    let w = &mut v.widgets;
    let r = CornerRadius::ZERO;
    w.noninteractive.bg_fill = BG;
    w.noninteractive.weak_bg_fill = BG;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;
    for (state, fill, stroke) in [
        (&mut w.inactive, BG, BORDER),
        (&mut w.hovered, SURFACE_2, BORDER_STRONG),
        (&mut w.active, SURFACE_3, ACCENT),
        (&mut w.open, SURFACE_2, BORDER_STRONG),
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
