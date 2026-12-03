//! Niri-style horizontal scrolling tiling layout.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/layout/**`).
//!
//! Places windows as full-height columns arranged left-to-right starting at
//! `usable.x - params.scroll_offset.round() as i32`. Each column has width
//! `((usable.width as f32) * scroll_column_width_ratio.clamp(0.2, 1.0)).round() as i32`
//! (clamped `>= 1`), with `inner_gap + 2 * border_width` spacing between adjacent columns so
//! outer borders never overlap.

use wm_ipc::Rect;

use crate::layout::{inner_spacing, usable_area, LayoutParams};

pub fn layout(window_ids: &[u64], params: &LayoutParams) -> Vec<(u64, Rect)> {
    if window_ids.is_empty() {
        return Vec::new();
    }

    let usable = usable_area(params);
    let spacing = inner_spacing(params);
    let ratio = if params.scroll_column_width_ratio.is_finite() {
        params.scroll_column_width_ratio.clamp(0.2, 1.0)
    } else {
        0.55
    };
    let col_w = (((usable.width as f32) * ratio).round() as i32).max(1);
    let scroll_px = if params.scroll_offset.is_finite() {
        params.scroll_offset.round() as i32
    } else {
        0
    };
    let start_x = usable.x.saturating_sub(scroll_px);
    let stride = col_w.saturating_add(spacing);

    let mut out = Vec::with_capacity(window_ids.len());
    for (idx, &wid) in window_ids.iter().enumerate() {
        let x = start_x.saturating_add((idx as i32).saturating_mul(stride));
        out.push((wid, Rect::new(x, usable.y, col_w, usable.height)));
    }
    out
}

