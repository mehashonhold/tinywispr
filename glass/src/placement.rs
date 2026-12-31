pub const TRAY_LOGICAL_W: f64 = 364.0;
pub const TRAY_LOGICAL_H: f64 = 452.0;
pub const CAPTION_LOGICAL_W: f64 = 420.0;
pub const CAPTION_LOGICAL_H: f64 = 28.0;
pub const CAPTION_BOTTOM_MARGIN_LOGICAL: f64 = 24.0;

/// Physical-pixel rectangle (inclusive left/top, exclusive right/bottom, matching Win32 `RECT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PhysRect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn center_x(self) -> i32 {
        self.left + self.width() / 2
    }

    pub fn center_y(self) -> i32 {
        self.top + self.height() / 2
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarEdge {
    Bottom,
    Top,
    Left,
    Right,
}

/// Infer which edge of `monitor` the taskbar occupies by comparing full bounds to `work` area.
/// Falls back to `Bottom` when the taskbar is auto-hidden or on another monitor.
pub fn detect_taskbar_edge(monitor: PhysRect, work: PhysRect) -> TaskbarEdge {
    let top_gap = (work.top - monitor.top).max(0);
    let bottom_gap = (monitor.bottom - work.bottom).max(0);
    let left_gap = (work.left - monitor.left).max(0);
    let right_gap = (monitor.right - work.right).max(0);

    let max_gap = top_gap.max(bottom_gap).max(left_gap).max(right_gap);
    if max_gap == 0 {
        return TaskbarEdge::Bottom;
    }
    if bottom_gap == max_gap {
        TaskbarEdge::Bottom
    } else if top_gap == max_gap {
        TaskbarEdge::Top
    } else if left_gap == max_gap {
        TaskbarEdge::Left
    } else {
        TaskbarEdge::Right
    }
}

/// Compute physical `(x, y, width, height)` for the tray window inside `work`, anchored near
/// `anchor` (the tray icon rectangle) on any taskbar side and DPI scale.
pub fn place_tray_window(
    anchor: Option<PhysRect>,
    monitor: PhysRect,
    work: PhysRect,
    scale: f64,
) -> (i32, i32, u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let w = (TRAY_LOGICAL_W * scale)
        .round()
        .max(1.0)
        .min(work.width().max(1) as f64) as i32;
    let h = (TRAY_LOGICAL_H * scale)
        .round()
        .max(1.0)
        .min(work.height().max(1) as f64) as i32;

    let edge = detect_taskbar_edge(monitor, work);
    let (mut x, mut y) = match edge {
        TaskbarEdge::Bottom => {
            let x = anchor.map_or(work.right - w, |a| a.center_x() - w / 2);
            (x, work.bottom - h)
        }
        TaskbarEdge::Top => {
            let x = anchor.map_or(work.right - w, |a| a.center_x() - w / 2);
            (x, work.top)
        }
        TaskbarEdge::Left => {
            let y = anchor.map_or(work.bottom - h, |a| a.center_y() - h / 2);
            (work.left, y)
        }
        TaskbarEdge::Right => {
            let y = anchor.map_or(work.bottom - h, |a| a.center_y() - h / 2);
            (work.right - w, y)
        }
    };

    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    x = x.clamp(work.left, max_x);
    y = y.clamp(work.top, max_y);
    (x, y, w as u32, h as u32)
}

/// Compute physical `(x, y, width, height)` for the indicator/caption window:
/// horizontally centred in `work`, 24 logical px above `work.bottom`.
pub fn place_caption_window(work: PhysRect, scale: f64) -> (i32, i32, u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let w = (CAPTION_LOGICAL_W * scale).round().max(1.0) as i32;
    let h = (CAPTION_LOGICAL_H * scale).round().max(1.0) as i32;
    let margin = (CAPTION_BOTTOM_MARGIN_LOGICAL * scale).round() as i32;

    let mut x = work.left + (work.width() - w) / 2;
    let mut y = work.bottom - margin - h;

    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    x = x.clamp(work.left, max_x);
    y = y.clamp(work.top, max_y);
    (x, y, w as u32, h as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_inside(x: i32, y: i32, w: u32, h: u32, work: PhysRect) {
        assert!(x >= work.left, "x={x} < left={}", work.left);
        assert!(y >= work.top, "y={y} < top={}", work.top);
        assert!(
            x + w as i32 <= work.right,
            "right={} > work.right={}",
            x + w as i32,
            work.right
        );
        assert!(
            y + h as i32 <= work.bottom,
            "bottom={} > work.bottom={}",
            y + h as i32,
            work.bottom
        );
    }

    #[test]
    fn tray_placement_handles_all_four_taskbar_sides_and_dpi_scales() {
        for (scale, mon_w, mon_h) in [
            (1.0f64, 1920, 1080),
            (1.25, 1920, 1080),
            (1.5, 2560, 1440),
            (2.0, 3840, 2160),
        ] {
            let mon = PhysRect {
                left: 0,
                top: 0,
                right: mon_w,
                bottom: mon_h,
            };
            let tb = (48.0 * scale).round() as i32;
            let expected_w = (TRAY_LOGICAL_W * scale).round() as u32;
            let expected_h = (TRAY_LOGICAL_H * scale).round() as u32;

            // Bottom taskbar
            let work_b = PhysRect {
                left: 0,
                top: 0,
                right: mon_w,
                bottom: mon_h - tb,
            };
            assert_eq!(detect_taskbar_edge(mon, work_b), TaskbarEdge::Bottom);
            let anchor_b = PhysRect {
                left: mon_w - 170,
                top: mon_h - tb,
                right: mon_w - 138,
                bottom: mon_h,
            };
            let (x, y, w, h) = place_tray_window(Some(anchor_b), mon, work_b, scale);
            assert_eq!((w, h), (expected_w, expected_h));
            assert_eq!(y, work_b.bottom - h as i32);
            assert_inside(x, y, w, h, work_b);

            // Top taskbar
            let work_t = PhysRect {
                left: 0,
                top: tb,
                right: mon_w,
                bottom: mon_h,
            };
            assert_eq!(detect_taskbar_edge(mon, work_t), TaskbarEdge::Top);
            let anchor_t = PhysRect {
                left: mon_w - 170,
                top: 0,
                right: mon_w - 138,
                bottom: tb,
            };
            let (x, y, w, h) = place_tray_window(Some(anchor_t), mon, work_t, scale);
            assert_eq!(y, work_t.top);
            assert_inside(x, y, w, h, work_t);

            // Left taskbar
            let work_l = PhysRect {
                left: tb,
                top: 0,
                right: mon_w,
                bottom: mon_h,
            };
            assert_eq!(detect_taskbar_edge(mon, work_l), TaskbarEdge::Left);
            let anchor_l = PhysRect {
                left: 0,
                top: mon_h - 180,
                right: tb,
                bottom: mon_h - 148,
            };
            let (x, y, w, h) = place_tray_window(Some(anchor_l), mon, work_l, scale);
            assert_eq!(x, work_l.left);
            assert_inside(x, y, w, h, work_l);

            // Right taskbar
            let work_r = PhysRect {
                left: 0,
                top: 0,
                right: mon_w - tb,
                bottom: mon_h,
            };
            assert_eq!(detect_taskbar_edge(mon, work_r), TaskbarEdge::Right);
            let anchor_r = PhysRect {
                left: mon_w - tb,
                top: mon_h - 180,
                right: mon_w,
                bottom: mon_h - 148,
            };
            let (x, y, w, h) = place_tray_window(Some(anchor_r), mon, work_r, scale);
            assert_eq!(x, work_r.right - w as i32);
            assert_inside(x, y, w, h, work_r);
        }
    }

    #[test]
    fn caption_placement_centers_24_logical_px_above_work_area_bottom() {
        let work = PhysRect {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1040,
        };
        for scale in [1.0, 1.5, 2.0] {
            let (x, y, w, h) = place_caption_window(work, scale);
            let exp_w = (CAPTION_LOGICAL_W * scale).round() as u32;
            let exp_h = (CAPTION_LOGICAL_H * scale).round() as u32;
            let exp_margin = (CAPTION_BOTTOM_MARGIN_LOGICAL * scale).round() as i32;
            assert_eq!((w, h), (exp_w, exp_h));
            assert_eq!(x, work.left + (work.width() - exp_w as i32) / 2);
            assert_eq!(y, work.bottom - exp_margin - exp_h as i32);
            assert_inside(x, y, w, h, work);
        }
    }
}
