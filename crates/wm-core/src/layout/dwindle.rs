//! Dwindle (BSP) tiling layout.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/layout/**`).
//!
//! At each partitioning step, the remaining usable rectangle is divided along its wider dimension
//! (`width >= height` splits vertically into left/right; `height > width` splits horizontally into
//! top/bottom), leaving `inner_gap + 2 * border_width` spacing between the two halves so outer
//! window borders never overlap. The current window takes the first half and partitioning continues
//! on the second half until the last window occupies the remaining rectangle.

use wm_ipc::Rect;

use crate::layout::{inner_spacing, usable_area, LayoutParams};

pub fn layout(window_ids: &[u64], params: &LayoutParams) -> Vec<(u64, Rect)> {
    if window_ids.is_empty() {
        return Vec::new();
    }

    let spacing = inner_spacing(params);
    let mut remaining = usable_area(params);
    let mut out = Vec::with_capacity(window_ids.len());

    for (idx, &wid) in window_ids.iter().enumerate() {
        if idx + 1 == window_ids.len() {
            out.push((wid, remaining));
            break;
        }

        if remaining.width >= remaining.height {
            // Vertical split (left / right).
            let avail = remaining.width.saturating_sub(spacing);
            let (first_w, second_w) = if avail >= 2 {
                let first = avail / 2;
                (first, avail - first)
            } else {
                (1, 1)
            };
            out.push((
                wid,
                Rect::new(remaining.x, remaining.y, first_w, remaining.height),
            ));
            remaining = Rect::new(
                remaining.x.saturating_add(first_w).saturating_add(spacing),
                remaining.y,
                second_w,
                remaining.height,
            );
        } else {
            // Horizontal split (top / bottom).
            let avail = remaining.height.saturating_sub(spacing);
            let (first_h, second_h) = if avail >= 2 {
                let first = avail / 2;
                (first, avail - first)
            } else {
                (1, 1)
            };
            out.push((
                wid,
                Rect::new(remaining.x, remaining.y, remaining.width, first_h),
            ));
            remaining = Rect::new(
                remaining.x,
                remaining.y.saturating_add(first_h).saturating_add(spacing),
                remaining.width,
                second_h,
            );
        }
    }

    out
}

