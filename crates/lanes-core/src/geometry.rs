//! Display geometry: numbering monitors, choosing one per desktop, letterboxing, and mapping
//! viewer coordinates to the host's normalized coordinates.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self { left, top, right: left + width, bottom: top + height }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    pub rect: Rect,
    pub primary: bool,
}

/// Monitors are numbered left to right (then top to bottom), matching the physical desk.
pub fn sort_left_to_right(monitors: &mut [Monitor]) {
    monitors.sort_by_key(|m| (m.rect.left, m.rect.top));
}

/// Monitor for the desktop at `index` (0-based). An explicit `wanted` index wins if it exists;
/// otherwise lane 1 goes to the main monitor and the next lanes to the others, nearest to the
/// main one first (left before right); with fewer monitors the main one is used.
pub fn target_monitor(sorted: &[Monitor], index: usize, wanted: Option<u32>) -> Option<Monitor> {
    let order = default_order(sorted);
    wanted
        .and_then(|w| sorted.get(w as usize))
        .or_else(|| order.get(index).map(|&i| &sorted[i]))
        .or_else(|| sorted.iter().find(|m| m.primary))
        .or_else(|| sorted.first())
        .copied()
}

/// Monitor indexes in the order lanes take them by default: the main monitor, then the others
/// by distance from it (left before right at the same distance).
pub fn default_order(sorted: &[Monitor]) -> Vec<usize> {
    let main = sorted.iter().position(|m| m.primary).unwrap_or(0);
    let Some(m) = sorted.get(main) else { return Vec::new() };
    let centre = |r: Rect| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let (mx, my) = centre(m.rect);
    let mut others: Vec<usize> = (0..sorted.len()).filter(|&i| i != main).collect();
    others.sort_by_key(|&i| {
        let (x, y) = centre(sorted[i].rect);
        ((x - mx).abs() as i64 + (y - my).abs() as i64, x)
    });
    std::iter::once(main).chain(others).collect()
}

/// "Main", "Left", "Right", "Above", "Below" (numbered when two are on the same side), with the
/// size: how the monitor at `index` is called in Settings.
pub fn describe(sorted: &[Monitor], index: usize) -> String {
    let Some(m) = sorted.get(index) else { return format!("Monitor {}", index + 1) };
    let size = format!("{}×{}", m.rect.width(), m.rect.height());
    let main = sorted.iter().find(|m| m.primary).copied().unwrap_or(sorted[0]);
    let side = |r: Rect| {
        if r == main.rect {
            "Main"
        } else if r.right <= main.rect.left {
            "Left"
        } else if r.left >= main.rect.right {
            "Right"
        } else if r.bottom <= main.rect.top {
            "Above"
        } else {
            "Below"
        }
    };
    let name = side(m.rect);
    let same: Vec<usize> = (0..sorted.len()).filter(|&i| side(sorted[i].rect) == name).collect();
    if same.len() > 1 {
        let n = same.iter().position(|&i| i == index).unwrap_or(0) + 1;
        format!("{name} {n} · {size}")
    } else {
        format!("{name} · {size}")
    }
}

/// Largest rect with the source aspect ratio, centered in `dst` (letterbox / pillarbox).
pub fn fit(src_w: u32, src_h: u32, dst: Rect) -> Rect {
    if src_w == 0 || src_h == 0 || dst.width() <= 0 || dst.height() <= 0 {
        return dst;
    }
    let (dw, dh) = (dst.width() as i64, dst.height() as i64);
    let (sw, sh) = (src_w as i64, src_h as i64);
    let (w, h) = if dw * sh <= dh * sw { (dw, dw * sh / sw) } else { (dh * sw / sh, dh) };
    Rect::new(dst.left + ((dw - w) / 2) as i32, dst.top + ((dh - h) / 2) as i32, w as i32, h as i32)
}

/// Normalized coordinate (0..=65535 per axis) of point `(x, y)` inside `video`, clamped to its edges.
pub fn normalize_point(x: i32, y: i32, video: Rect) -> (u16, u16) {
    let n = |v: i32, lo: i32, len: i32| -> u16 {
        if len <= 1 {
            return 0;
        }
        let (v, span) = ((v - lo).clamp(0, len - 1) as i64, len as i64 - 1);
        ((v * 65535 + span / 2) / span) as u16
    };
    (n(x, video.left, video.width()), n(y, video.top, video.height()))
}

/// Inverse of [`normalize_point`] onto a host display.
pub fn denormalize_point(nx: u16, ny: u16, display: Rect) -> (i32, i32) {
    let d = |n: u16, lo: i32, len: i32| lo + ((n as i64 * (len.max(1) as i64 - 1) + 32767) / 65535) as i32;
    (d(nx, display.left, display.width()), d(ny, display.top, display.height()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(left: i32, primary: bool) -> Monitor {
        Monitor { rect: Rect::new(left, 0, 1920, 1080), primary }
    }

    #[test]
    fn sorts_by_position_not_enumeration_order() {
        let mut m = vec![mon(1920, true), mon(-1920, false), mon(0, false)];
        sort_left_to_right(&mut m);
        assert_eq!(m.iter().map(|m| m.rect.left).collect::<Vec<_>>(), vec![-1920, 0, 1920]);
    }

    #[test]
    fn explicit_then_main_then_nearest() {
        let m = [mon(0, false), mon(1920, true)];
        assert_eq!(target_monitor(&m, 0, Some(0)).unwrap().rect.left, 0);
        assert_eq!(target_monitor(&m, 0, Some(7)).unwrap().rect.left, 1920, "missing: like Auto");
        assert_eq!(target_monitor(&m, 0, None).unwrap().rect.left, 1920, "lane 1 on the main monitor");
        assert_eq!(target_monitor(&m, 1, None).unwrap().rect.left, 0, "lane 2 on the other one");
        assert_eq!(target_monitor(&m, 2, None).unwrap().rect.left, 1920);
        assert!(target_monitor(&[], 0, None).is_none());
        // Left, main, right: the left one is as near as the right one and comes first.
        let three = [mon(-1920, false), mon(0, true), mon(1920, false)];
        assert_eq!(default_order(&three), vec![1, 0, 2]);
    }

    #[test]
    fn monitors_are_named_by_where_they_are() {
        let three = [mon(-1920, false), mon(0, true), mon(1920, false)];
        assert_eq!(describe(&three, 0), "Left · 1920×1080");
        assert_eq!(describe(&three, 1), "Main · 1920×1080");
        assert_eq!(describe(&three, 2), "Right · 1920×1080");
        let two_left = [mon(-3840, false), mon(-1920, false), mon(0, true)];
        assert_eq!(describe(&two_left, 1), "Left 2 · 1920×1080");
    }

    #[test]
    fn fit_letterboxes_and_pillarboxes() {
        // 16:9 video on a 16:10 screen -> bars top/bottom
        assert_eq!(fit(1920, 1080, Rect::new(0, 0, 1920, 1200)), Rect::new(0, 60, 1920, 1080));
        // 16:9 video on a 4:3 window -> bars top/bottom
        assert_eq!(fit(1600, 900, Rect::new(10, 10, 800, 600)), Rect::new(10, 85, 800, 450));
        // 4:3 video on 16:9 -> bars left/right
        assert_eq!(fit(1024, 768, Rect::new(0, 0, 1920, 1080)), Rect::new(240, 0, 1440, 1080));
    }

    #[test]
    fn point_mapping_round_trips_corners() {
        let video = Rect::new(240, 0, 1440, 1080);
        assert_eq!(normalize_point(240, 0, video), (0, 0));
        assert_eq!(normalize_point(1679, 1079, video), (65535, 65535));
        assert_eq!(normalize_point(0, 5000, video), (0, 65535), "clamped");
        let host = Rect::new(-2560, 0, 2560, 1440);
        assert_eq!(denormalize_point(0, 0, host), (-2560, 0));
        assert_eq!(denormalize_point(65535, 65535, host), (-1, 1439));
        let (nx, ny) = normalize_point(960, 540, Rect::new(0, 0, 1920, 1080));
        assert_eq!(denormalize_point(nx, ny, Rect::new(0, 0, 1920, 1080)), (960, 540));
    }
}
