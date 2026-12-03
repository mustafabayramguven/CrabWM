//! Layout engine dispatcher and pure geometry algorithms (Master-Stack, Dwindle, Scrolling).
//!
//! Ownership: Worker H2 (`crates/wm-core/src/layout/**`).
//!
//! # Gap & Border Geometry Convention
//! Borders are rendered *outside* each window's logical content [`Rect`] with `border_width`
//! pixels on every side (`[x - bw, x + width + bw]` x `[y - bw, y + height + bw]`).
//! To ensure borders never clip outside the output area or overlap adjacent windows:
//! - Outer inset from `params.area` to window content edges is `outer_gap + border_width`.
//! - Spacing between adjacent window content rects is `inner_gap + 2 * border_width`, leaving
//!   exactly `inner_gap` pixels of clear gap between their outer border edges.

pub mod dwindle;
pub mod master_stack;
pub mod scrolling;

use wm_ipc::{LayoutKind, Rect};

/// Pure geometry inputs for workspace layout computation.
#[derive(Debug, Clone, Copy)]
pub struct LayoutParams {
    pub area: Rect,
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub border_width: u32,
    pub master_ratio: f32,
    pub scroll_column_width_ratio: f32,
    pub scroll_offset: f64,
}

/// Outer inset from `params.area` to window content edges (`outer_gap + border_width`).
#[inline]
pub(crate) fn outer_margin(params: &LayoutParams) -> i32 {
    let bw = i32::try_from(params.border_width).unwrap_or(0);
    params.outer_gap.max(0).saturating_add(bw)
}

/// Minimum spacing between adjacent window content rects (`inner_gap + 2 * border_width`).
#[inline]
pub(crate) fn inner_spacing(params: &LayoutParams) -> i32 {
    let bw = i32::try_from(params.border_width).unwrap_or(0);
    params.inner_gap.max(0).saturating_add(bw.saturating_mul(2))
}

/// Usable content rectangle inset by `outer_gap + border_width` on all four sides.
#[inline]
pub(crate) fn usable_area(params: &LayoutParams) -> Rect {
    let margin = outer_margin(params);
    Rect::new(
        params.area.x.saturating_add(margin),
        params.area.y.saturating_add(margin),
        params
            .area
            .width
            .saturating_sub(margin.saturating_mul(2))
            .max(1),
        params
            .area
            .height
            .saturating_sub(margin.saturating_mul(2))
            .max(1),
    )
}

/// Computes target logical rectangles for `window_ids` using `kind`.
pub fn compute_layout(kind: LayoutKind, window_ids: &[u64], params: &LayoutParams) -> Vec<(u64, Rect)> {
    match kind {
        LayoutKind::MasterStack => master_stack::layout(window_ids, params),
        LayoutKind::Dwindle => dwindle::layout(window_ids, params),
        LayoutKind::Scrolling => scrolling::layout(window_ids, params),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_params() -> LayoutParams {
        LayoutParams {
            area: Rect::new(100, 50, 1280, 800),
            inner_gap: 8,
            outer_gap: 12,
            border_width: 3,
            master_ratio: 0.55,
            scroll_column_width_ratio: 0.5,
            scroll_offset: 0.0,
        }
    }

    fn expand_border(r: Rect, bw: u32) -> Rect {
        let bw = bw as i32;
        Rect::new(r.x - bw, r.y - bw, r.width + 2 * bw, r.height + 2 * bw)
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        let a_right = a.x + a.width;
        let a_bottom = a.y + a.height;
        let b_right = b.x + b.width;
        let b_bottom = b.y + b.height;
        a.x < b_right && b.x < a_right && a.y < b_bottom && b.y < a_bottom
    }

    fn rect_contained_in(inner: Rect, outer: Rect) -> bool {
        inner.x >= outer.x
            && inner.y >= outer.y
            && inner.x + inner.width <= outer.x + outer.width
            && inner.y + inner.height <= outer.y + outer.height
    }

    fn assert_common_invariants(
        kind: LayoutKind,
        ids: &[u64],
        params: &LayoutParams,
        check_containment: bool,
    ) -> Vec<(u64, Rect)> {
        let placements = compute_layout(kind, ids, params);
        assert_eq!(placements.len(), ids.len(), "window count mismatch for {kind:?}");
        let out_ids: Vec<u64> = placements.iter().map(|(id, _)| *id).collect();
        assert_eq!(out_ids, ids, "window ID order mismatch for {kind:?}");

        let usable = usable_area(params);
        let outer_inset = Rect::new(
            params.area.x + params.outer_gap,
            params.area.y + params.outer_gap,
            params.area.width - 2 * params.outer_gap,
            params.area.height - 2 * params.outer_gap,
        );

        for (id, rect) in &placements {
            assert!(
                !rect.is_empty(),
                "window {id} has empty rect {rect:?} in {kind:?}"
            );
            if check_containment {
                assert!(
                    rect_contained_in(*rect, usable),
                    "window {id} rect {rect:?} escapes usable area {usable:?} in {kind:?}"
                );
                let bordered = expand_border(*rect, params.border_width);
                assert!(
                    rect_contained_in(bordered, outer_inset),
                    "window {id} border rect {bordered:?} escapes outer gap area {outer_inset:?} in {kind:?}"
                );
            }
        }

        // Verify zero overlap between any pair of windows including their outer border rings.
        for i in 0..placements.len() {
            let border_a = expand_border(placements[i].1, params.border_width);
            for j in (i + 1)..placements.len() {
                let border_b = expand_border(placements[j].1, params.border_width);
                assert!(
                    !rects_overlap(border_a, border_b),
                    "border rects overlap between windows {} ({border_a:?}) and {} ({border_b:?}) in {kind:?}",
                    placements[i].0,
                    placements[j].0
                );
            }
        }

        placements
    }

    #[test]
    fn all_layouts_invariants_across_window_counts() {
        let params = sample_params();
        for count in [0usize, 1, 2, 3, 5] {
            let ids: Vec<u64> = (10..10 + count as u64).collect();
            assert_common_invariants(LayoutKind::MasterStack, &ids, &params, true);
            assert_common_invariants(LayoutKind::Dwindle, &ids, &params, true);
            assert_common_invariants(LayoutKind::Scrolling, &ids, &params, false);
        }
    }

    #[test]
    fn master_stack_exact_gaps_and_flush_bottom() {
        let params = sample_params();
        let usable = usable_area(&params);
        let spacing = inner_spacing(&params);
        assert_eq!(spacing, 8 + 2 * 3);

        // Single window fills usable area exactly.
        let single = assert_common_invariants(LayoutKind::MasterStack, &[1], &params, true);
        assert_eq!(single[0].1, usable);

        // 4 windows -> 1 master + 3 stacked (height 770 - 2*14 = 742, 742 % 3 == 1 remainder).
        let four =
            assert_common_invariants(LayoutKind::MasterStack, &[1, 2, 3, 4], &params, true);
        let master = four[0].1;
        assert_eq!(master.x, usable.x);
        assert_eq!(master.y, usable.y);
        assert_eq!(master.height, usable.height);

        let stack: Vec<Rect> = four[1..].iter().map(|(_, r)| *r).collect();
        // Exact horizontal spacing between master and every stack window, flush right edge.
        for s in &stack {
            assert_eq!(s.x - (master.x + master.width), spacing);
            assert_eq!(s.x + s.width, usable.x + usable.width);
        }
        // Exact vertical spacing between adjacent stack windows and flush bottom with master.
        assert_eq!(stack[0].y, master.y);
        for pair in stack.windows(2) {
            assert_eq!(pair[1].y - (pair[0].y + pair[0].height), spacing);
        }
        let last_stack = stack.last().unwrap();
        assert_eq!(
            last_stack.y + last_stack.height,
            master.y + master.height,
            "last stack window must align flush with master bottom"
        );
    }

    #[test]
    fn dwindle_bsp_split_directions_and_exact_spacing() {
        let params = sample_params();
        let usable = usable_area(&params);
        let spacing = inner_spacing(&params);

        let single = assert_common_invariants(LayoutKind::Dwindle, &[1], &params, true);
        assert_eq!(single[0].1, usable);

        let five =
            assert_common_invariants(LayoutKind::Dwindle, &[1, 2, 3, 4, 5], &params, true);
        let r0 = five[0].1;
        let r1 = five[1].1;
        let r2 = five[2].1;
        let r3 = five[3].1;
        let r4 = five[4].1;

        // First split: usable is landscape (1250 >= 770) -> vertical left/right.
        assert_eq!(r0.x, usable.x);
        assert_eq!(r0.y, usable.y);
        assert_eq!(r0.height, usable.height);
        assert_eq!(r1.x - (r0.x + r0.width), spacing);

        // Second split: right half is portrait (618 < 770) -> horizontal top/bottom.
        assert_eq!(r1.y, usable.y);
        assert_eq!(r1.x + r1.width, usable.x + usable.width);
        assert_eq!(r2.y - (r1.y + r1.height), spacing);

        // Third split: bottom-right is landscape (618 >= 378) -> vertical left/right.
        assert_eq!(r2.x, r1.x);
        assert_eq!(r2.y + r2.height, usable.y + usable.height);
        assert_eq!(r3.x - (r2.x + r2.width), spacing);

        // Fourth split: remaining bottom-right is portrait (302 < 378) -> horizontal top/bottom.
        assert_eq!(r3.y, r2.y);
        assert_eq!(r4.y - (r3.y + r3.height), spacing);
        assert_eq!(r4.x, r3.x);
        assert_eq!(r4.x + r4.width, usable.x + usable.width);
        assert_eq!(r4.y + r4.height, usable.y + usable.height);
    }

    #[test]
    fn scrolling_column_width_spacing_and_offset() {
        let mut params = sample_params();
        params.scroll_column_width_ratio = 0.55;
        params.scroll_offset = 0.0;

        let usable = usable_area(&params);
        let spacing = inner_spacing(&params);
        let expected_col_w = ((usable.width as f32) * 0.55).round() as i32;

        let zero_offset =
            assert_common_invariants(LayoutKind::Scrolling, &[1, 2, 3, 4, 5], &params, false);
        assert_eq!(zero_offset[0].1.x, usable.x);
        for (_, r) in &zero_offset {
            assert_eq!(r.y, usable.y);
            assert_eq!(r.height, usable.height);
            assert_eq!(r.width, expected_col_w);
        }
        for pair in zero_offset.windows(2) {
            assert_eq!(pair[1].1.x - (pair[0].1.x + pair[0].1.width), spacing);
        }

        // Shifting viewport by scroll_offset moves every column left by exactly round(scroll_offset).
        params.scroll_offset = 245.6;
        let shifted =
            assert_common_invariants(LayoutKind::Scrolling, &[1, 2, 3, 4, 5], &params, false);
        for ((id_a, a), (id_b, b)) in zero_offset.iter().zip(shifted.iter()) {
            assert_eq!(id_a, id_b);
            assert_eq!(b.x, a.x - 246);
            assert_eq!(b.y, a.y);
            assert_eq!(b.width, a.width);
            assert_eq!(b.height, a.height);
        }
    }

    #[test]
    fn dwindle_portrait_splits_horizontally_first() {
        let mut params = sample_params();
        params.area = Rect::new(0, 0, 700, 1200);
        let spacing = inner_spacing(&params);

        let two = assert_common_invariants(LayoutKind::Dwindle, &[1, 2], &params, true);
        assert_eq!(two[0].1.x, two[1].1.x);
        assert_eq!(two[0].1.width, two[1].1.width);
        assert_eq!(two[1].1.y - (two[0].1.y + two[0].1.height), spacing);
    }

    #[test]
    fn ratio_clamping_for_master_stack_and_scrolling() {
        let mut params = sample_params();
        params.master_ratio = 0.01;
        let low = assert_common_invariants(LayoutKind::MasterStack, &[1, 2], &params, true);
        params.master_ratio = 0.2;
        let clamped_low =
            assert_common_invariants(LayoutKind::MasterStack, &[1, 2], &params, true);
        assert_eq!(low, clamped_low);

        params.master_ratio = 0.99;
        let high = assert_common_invariants(LayoutKind::MasterStack, &[1, 2], &params, true);
        params.master_ratio = 0.85;
        let clamped_high =
            assert_common_invariants(LayoutKind::MasterStack, &[1, 2], &params, true);
        assert_eq!(high, clamped_high);

        params.scroll_column_width_ratio = 0.05;
        let scroll_low = assert_common_invariants(LayoutKind::Scrolling, &[1, 2], &params, false);
        params.scroll_column_width_ratio = 0.2;
        let scroll_clamped_low =
            assert_common_invariants(LayoutKind::Scrolling, &[1, 2], &params, false);
        assert_eq!(scroll_low, scroll_clamped_low);

        params.scroll_column_width_ratio = 1.5;
        let scroll_high = assert_common_invariants(LayoutKind::Scrolling, &[1, 2], &params, false);
        params.scroll_column_width_ratio = 1.0;
        let scroll_clamped_high =
            assert_common_invariants(LayoutKind::Scrolling, &[1, 2], &params, false);
        assert_eq!(scroll_high, scroll_clamped_high);
    }
}

