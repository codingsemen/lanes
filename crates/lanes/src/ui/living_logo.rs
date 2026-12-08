//! The About page's mark: the logo's three bars on springs. They rise toward the pointer, a click
//! sends a pulse through them, and sparks drift up off their tops.

use super::theme::*;
use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

/// The physics runs in fixed steps of this length, so it feels the same at any refresh rate.
const STEP: f32 = 1.0 / 60.0;
/// Resting heights, as in the logo (share of the tallest).
const REST: [f32; 3] = [0.86, 1.0, 0.74];

pub struct LivingLogo {
    /// Each bar's height (share of the tallest it can get) and speed.
    bars: [(f32, f32); 3],
    sparks: Vec<Spark>,
    /// Click pulses: centre (from the top left of the drawing) and radius.
    pulses: Vec<(Vec2, f32)>,
    /// Seconds since it started, and time not yet turned into steps.
    t: f32,
    pending: f32,
    seed: u32,
}

struct Spark {
    /// From the top left of the drawing.
    at: Vec2,
    rise: f32,
    life: f32,
    color: Color32,
}

impl Default for LivingLogo {
    fn default() -> Self {
        Self {
            bars: REST.map(|h| (h * 0.6, 0.0)),
            sparks: Vec::new(),
            pulses: Vec::new(),
            t: 0.0,
            pending: 0.0,
            seed: 0x9E37_79B9,
        }
    }
}

impl LivingLogo {
    /// Draws it across the available width, and asks for the next frame if `animate` (the window
    /// can be seen). Still, it moves whenever the window redraws anyway (the pointer over it).
    pub fn show(&mut self, ui: &mut Ui, height: f32, animate: bool) {
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
        let pointer = response.hover_pos().map(|p| p - rect.min);
        if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.pulses.push((at - rect.min, 0.0));
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand);

        let geo = Geometry::new(rect);
        self.pending = (self.pending + ui.input(|i| i.stable_dt).min(0.1)).min(0.1);
        while self.pending >= STEP {
            self.pending -= STEP;
            self.step(&geo, pointer);
        }
        self.paint(ui.painter(), &geo);
        if animate {
            ui.ctx().request_repaint();
        }
    }

    fn step(&mut self, g: &Geometry, pointer: Option<Vec2>) {
        self.t += STEP;
        for p in &mut self.pulses {
            p.1 += 240.0 * STEP;
        }
        let reach = g.size.length();
        self.pulses.retain(|p| p.1 < reach);

        for (i, rest) in REST.iter().enumerate() {
            let centre = g.bar_centre(i);
            let mut target = rest * 0.6 + (self.t * 1.6 + i as f32 * 1.3).sin() * 0.03;
            if let Some(m) = pointer {
                let d = m.x - centre;
                target += 0.4 * (-d * d / (2.0 * 55.0 * 55.0)).exp();
            }
            let top = vec2(centre, g.base - self.bars[i].0 * g.max);
            for (at, r) in &self.pulses {
                if ((top - *at).length() - r).abs() < 18.0 {
                    target += 0.2;
                }
            }
            let (h, v) = &mut self.bars[i];
            *v = (*v + (target - *h) * 0.12) * 0.78;
            *h = (*h + *v).clamp(0.06, 1.05);
            let top = g.base - *h * g.max - 2.0;

            if self.random() < 0.22 {
                let x = g.bar_left(i) + self.random() * g.bar_w;
                let rise = 0.6 + self.random() * 1.2;
                let color = if i == 2 { ACCENT } else { TEXT };
                self.sparks.push(Spark { at: vec2(x, top), rise, life: 1.0, color });
            }
        }
        for s in &mut self.sparks {
            s.at.y -= s.rise;
            s.life -= 0.012;
        }
        self.sparks.retain(|s| s.life > 0.0 && s.at.y > 0.0);
    }

    fn paint(&self, painter: &egui::Painter, g: &Geometry) {
        let painter = painter.with_clip_rect(g.rect);
        let o = g.rect.min.to_vec2();
        for (at, r) in &self.pulses {
            let fade = 1.0 - r / g.size.length();
            painter.circle_stroke(Pos2::ZERO + o + *at, *r, Stroke::new(1.5, ACCENT.gamma_multiply(0.35 * fade)));
        }
        for (i, (height, _)) in self.bars.iter().enumerate() {
            let h = height * g.max;
            let bar = Rect::from_min_max(pos2(g.bar_left(i), g.base - h), pos2(g.bar_left(i) + g.bar_w, g.base));
            painter.rect_filled(bar.translate(o), CornerRadius::ZERO, if i == 2 { ACCENT } else { TEXT });
        }
        for s in &self.sparks {
            let r = Rect::from_min_size(Pos2::ZERO + o + s.at, vec2(2.0, 2.0));
            painter.rect_filled(r, CornerRadius::ZERO, s.color.gamma_multiply(s.life * 0.8));
        }
        let left = g.rect.left() + g.size.x * 0.15;
        let right = g.rect.right() - g.size.x * 0.15;
        let y = g.rect.top() + g.base + 0.5;
        painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.0, BORDER));
        painter.text(pos2(g.rect.center().x, y + 12.0), Align2::CENTER_TOP, "L A N E S", mono_semibold(13.0), TEXT);
    }

    /// A number from 0 to 1 (xorshift, plenty for sparks).
    fn random(&mut self) -> f32 {
        let mut x = self.seed;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.seed = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// Where things go in a drawing of this size (relative to its top left).
struct Geometry {
    rect: Rect,
    size: Vec2,
    bar_w: f32,
    gap: f32,
    x0: f32,
    base: f32,
    max: f32,
}

impl Geometry {
    fn new(rect: Rect) -> Self {
        let size = rect.size();
        let bar_w = (size.x * 0.07).min(34.0);
        let gap = bar_w * 0.9;
        let x0 = size.x / 2.0 - (bar_w * 3.0 + gap * 2.0) / 2.0;
        Self { rect, size, bar_w, gap, x0, base: size.y * 0.76, max: size.y * 0.6 }
    }

    fn bar_left(&self, i: usize) -> f32 {
        self.x0 + i as f32 * (self.bar_w + self.gap)
    }

    fn bar_centre(&self, i: usize) -> f32 {
        self.bar_left(i) + self.bar_w / 2.0
    }
}
