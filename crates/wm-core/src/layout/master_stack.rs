//! Master-Stack tiling layout.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/layout/**`).
//!
//! Geometry contract (borders are rendered outside each content [`Rect`] with `border_width`
//! pixels on every side):
//! - Outer inset from `params.area` to window content edges = `outer_gap + border_width`.
//! - Spacing between adjacent window content rects = `inner_gap + 2 * border_width`.
//! - A single window fills the entire usable area.
//! - For 2+ windows, the first window occupies the left master column (`master_ratio` clamped to
//!   `0.2..=0.85`), and remaining windows are stacked vertically on the right with remainder pixels
//!   distributed across stack windows so the last stack window aligns flush with the master bottom.

use wm_ipc::Rect;

use crate::layout::{inner_spacing, usable_area, LayoutParams};

pub fn layout(window_ids: &[u64], params: &LayoutParams) -> Vec<(u64, Rect)> {
    if window_ids.is_empty() {
        return Vec::new();
    }

    let usable = usable_area(params);
    if window_ids.len() == 1 {
        return vec![(window_ids[0], usable)];
    }

    let spacing = inner_spacing(params);
    let ratio = if params.master_ratio.is_finite() {
        params.master_ratio.clamp(0.2, 0.85)
    } else {
        0.55
    };

    // Split usable width into master + spacing + stack so outer right edges align flush.
    let available_w = usable.width.saturating_sub(spacing);
    let (master_w, stack_w) = if available_w >= 2 {
        let mw = (((available_w as f32) * ratio).round() as i32).clamp(1, available_w - 1);
        (mw, available_w - mw)
    } else {
        (1, 1)
    };
    let stack_x = usable.x.saturating_add(master_w).saturating_add(spacing);

    let mut out = Vec::with_capacity(window_ids.len());
    out.push((
        window_ids[0],
        Rect::new(usable.x, usable.y, master_w, usable.height),
    ));

    let stack = &window_ids[1..];
    let count = stack.len() as i32;
    let total_spacing = spacing.saturating_mul(count - 1);
    let available_h = usable.height.saturating_sub(total_spacing);

    let mut y = usable.y;
    if available_h >= count {
        let base_h = available_h / count;
        let remainder = available_h % count;
        for (idx, &wid) in stack.iter().enumerate() {
            let h = base_h + if (idx as i32) < remainder { 1 } else { 0 };
            out.push((wid, Rect::new(stack_x, y, stack_w, h)));
            y = y.saturating_add(h).saturating_add(spacing);
        }
    } else {
        for &wid in stack {
            out.push((wid, Rect::new(stack_x, y, stack_w, 1)));
            y = y.saturating_add(1).saturating_add(spacing);
        }
    }

    out
}

