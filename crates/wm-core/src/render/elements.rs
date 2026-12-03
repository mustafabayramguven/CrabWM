//! Unified Smithay render element composition: cursors, `wlr-layer-shell` stacking,
//! per-window opacity, and 4-strip solid perimeter borders.
//!
//! Front-to-back stacking order emitted for `OutputDamageTracker`:
//! 1. Cursor (pointer or dedicated graphics tablet Xcursor / client cursor surface)
//! 2. Upper `wlr-layer-shell` layers (`Layer::Overlay`, then `Layer::Top`)
//! 3. Mapped windows in `Space` front-to-back order (`space.elements().rev()`) with
//!    per-window effective opacity and 4 non-overlapping solid perimeter border strips
//! 4. Lower `wlr-layer-shell` layers (`Layer::Bottom`, then `Layer::Background`)
//!
//! Ownership: Worker H1 (`crates/wm-core/src/render/**`).

use std::collections::HashMap;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement,
};
use smithay::backend::renderer::element::{render_elements, AsRenderElements, Id, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{ImportAll, ImportMem};
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Scale, Transform};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::Layer;
use tracing::warn;
use wm_ipc::{AppearanceConfig, CursorSource};

use crate::input::cursor::CursorManager;
use crate::render::parse_clear_color;
use crate::state::WmState;

render_elements! {
    /// Unified compositor render elements composed front-to-back for `OutputDamageTracker`.
    pub OutputRenderElement<R> where
        R: ImportAll + ImportMem;
    /// Wayland surfaces (windows, popups, layer-shell surfaces, client cursor surfaces).
    Wayland = WaylandSurfaceRenderElement<R>,
    /// Solid color geometry (active/inactive window perimeter border strips).
    Solid = SolidColorRenderElement,
    /// Memory-backed bitmap sprite (independent pointer & tablet Xcursor bitmaps).
    CursorBitmap = MemoryRenderBufferRenderElement<R>,
}

/// Caches an uploaded [`MemoryRenderBuffer`] keyed by [`CursorManager::generation`] so
/// Xcursor bitmaps are copied/imported only when the active cursor source or theme changes.
#[derive(Debug, Default)]
pub struct CursorTextureCache {
    cached_generation: Option<u64>,
    buffer: Option<MemoryRenderBuffer>,
    hotspot: Point<i32, Logical>,
}

impl CursorTextureCache {
    /// Returns the cached cursor buffer and hotspot, refreshing from `cursor` only when
    /// `cursor.generation()` changes.
    pub fn get_or_update(
        &mut self,
        cursor: &CursorManager,
    ) -> Option<(&MemoryRenderBuffer, Point<i32, Logical>)> {
        let generation = cursor.generation();
        if self.cached_generation != Some(generation) {
            self.cached_generation = Some(generation);
            self.buffer = None;
            self.hotspot = (0, 0).into();

            if let Some(bitmap) = cursor.active_bitmap() {
                if bitmap.width > 0 && bitmap.height > 0 {
                    let expected_bytes = (bitmap.width as usize)
                        .saturating_mul(bitmap.height as usize)
                        .saturating_mul(4);
                    if let (Ok(w), Ok(h)) = (i32::try_from(bitmap.width), i32::try_from(bitmap.height))
                    {
                        if bitmap.rgba.len() >= expected_bytes {
                            // `CursorBitmap::rgba` is premultiplied [R, G, B, A] bytes, which
                            // corresponds to DRM `Fourcc::Abgr8888` on little-endian Linux.
                            let mem_buf = MemoryRenderBuffer::from_slice(
                                &bitmap.rgba[..expected_bytes],
                                Fourcc::Abgr8888,
                                (w, h),
                                1,
                                Transform::Normal,
                                None,
                            );
                            self.buffer = Some(mem_buf);
                            self.hotspot = (bitmap.xhot, bitmap.yhot).into();
                        } else {
                            warn!(
                                width = bitmap.width,
                                height = bitmap.height,
                                actual_len = bitmap.rgba.len(),
                                expected_bytes,
                                "ignoring truncated cursor bitmap"
                            );
                        }
                    }
                }
            }
        }

        self.buffer.as_ref().map(|buf| (buf, self.hotspot))
    }

    #[cfg(test)]
    pub fn cached_generation(&self) -> Option<u64> {
        self.cached_generation
    }
}

/// Persistent per-output render cache owned by the display backend across frames.
///
/// Retains the cached cursor [`MemoryRenderBuffer`] and stable per-window [`SolidColorBuffer`]
/// instances so `OutputDamageTracker` sees stable element IDs and emits zero spurious damage
/// for static windows and borders.
#[derive(Debug, Default)]
pub struct OutputRenderCache {
    pub cursor: CursorTextureCache,
    border_buffers: HashMap<u64, [SolidColorBuffer; 4]>,
}

/// Computes the 4 non-overlapping logical border strips (`[top, bottom, left, right]`)
/// framing `window_rect` externally by `border_width` pixels.
///
/// Returns `None` when `fullscreen` is true, `border_width == 0`, or `window_rect` is empty.
/// Framing with 4 perimeter strips instead of a filled background box ensures translucent
/// windows (`inactive_opacity < 1.0`) never show an opaque solid rectangle behind their interior.
pub fn border_strip_rects(
    window_rect: Rectangle<i32, Logical>,
    border_width: u32,
    fullscreen: bool,
) -> Option<[Rectangle<i32, Logical>; 4]> {
    if fullscreen || border_width == 0 || window_rect.size.w <= 0 || window_rect.size.h <= 0 {
        return None;
    }

    let bw = i32::try_from(border_width).ok()?;
    let x = window_rect.loc.x;
    let y = window_rect.loc.y;
    let w = window_rect.size.w;
    let h = window_rect.size.h;
    let outer_w = w.saturating_add(bw.saturating_mul(2));

    let top = Rectangle::new(
        (x.saturating_sub(bw), y.saturating_sub(bw)).into(),
        (outer_w, bw).into(),
    );
    let bottom = Rectangle::new(
        (x.saturating_sub(bw), y.saturating_add(h)).into(),
        (outer_w, bw).into(),
    );
    let left = Rectangle::new((x.saturating_sub(bw), y).into(), (bw, h).into());
    let right = Rectangle::new((x.saturating_add(w), y).into(), (bw, h).into());

    Some([top, bottom, left, right])
}

/// Computes effective render alpha for a managed window based on its per-window opacity
/// and the compositor's active/inactive opacity settings, clamped to `[0.05, 1.0]`.
pub fn effective_window_opacity(
    window_opacity: f32,
    is_focused: bool,
    appearance: &AppearanceConfig,
) -> f32 {
    let role_opacity = if is_focused {
        appearance.active_opacity
    } else {
        appearance.inactive_opacity
    };
    let raw = window_opacity * role_opacity;
    if raw.is_finite() {
        raw.clamp(0.05, 1.0)
    } else {
        1.0
    }
}

/// Composes all render elements for `output` in strict front-to-back order.
pub fn collect_output_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    state: &WmState,
    cache: &mut OutputRenderCache,
) -> Vec<OutputRenderElement<GlesRenderer>> {
    let output_scale = Scale::from(output.current_scale().fractional_scale());
    let output_geo = state
        .space
        .output_geometry(output)
        .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()));

    let mut elements = Vec::new();

    // 1. Cursor (topmost)
    let pointer_rel = state.pointer_location - output_geo.loc.to_f64();
    push_cursor_elements(
        &mut elements,
        renderer,
        &mut cache.cursor,
        state,
        pointer_rel,
        output_scale,
    );

    // 2. Upper wlr-layer-shell surfaces (Overlay above Top)
    push_layer_elements(
        &mut elements,
        renderer,
        output,
        &[Layer::Overlay, Layer::Top],
        output_scale,
    );

    // 3. Mapped windows in Space front-to-back order with per-window opacity + 4-strip borders
    push_window_elements(
        &mut elements,
        renderer,
        output_geo,
        output_scale,
        state,
        cache,
    );

    // 4. Lower wlr-layer-shell surfaces (Bottom above Background)
    push_layer_elements(
        &mut elements,
        renderer,
        output,
        &[Layer::Bottom, Layer::Background],
        output_scale,
    );

    elements
}

fn push_cursor_bitmap(
    elements: &mut Vec<OutputRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    cache: &mut CursorTextureCache,
    state: &WmState,
    pointer_rel: Point<f64, Logical>,
    output_scale: Scale<f64>,
) {
    if let Some((buffer, hotspot)) = cache.get_or_update(&state.cursor) {
        let loc = (pointer_rel - hotspot.to_f64()).to_physical(output_scale);
        match MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            loc,
            buffer,
            None,
            None,
            None,
            Kind::Cursor,
        ) {
            Ok(elem) => elements.push(elem.into()),
            Err(err) => {
                warn!(error = %err, "failed to create cursor bitmap render element");
            }
        }
    }
}

fn push_cursor_surface(
    elements: &mut Vec<OutputRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    pointer_rel: Point<f64, Logical>,
    output_scale: Scale<f64>,
) -> bool {
    if !surface.alive() {
        return false;
    }

    let hotspot = with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|data| data.lock().unwrap().hotspot)
            .unwrap_or_default()
    });
    let loc = (pointer_rel - hotspot.to_f64()).to_physical_precise_round(output_scale);
    elements.extend(render_elements_from_surface_tree::<
        GlesRenderer,
        OutputRenderElement<GlesRenderer>,
    >(renderer, surface, loc, output_scale, 1.0, Kind::Cursor));
    true
}

fn push_cursor_elements(
    elements: &mut Vec<OutputRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    cache: &mut CursorTextureCache,
    state: &WmState,
    pointer_rel: Point<f64, Logical>,
    output_scale: Scale<f64>,
) {
    match state.active_cursor_source {
        CursorSource::Tablet => match &state.cursor_status {
            CursorImageStatus::Surface(surface) => {
                if !push_cursor_surface(elements, renderer, surface, pointer_rel, output_scale) {
                    push_cursor_bitmap(
                        elements,
                        renderer,
                        cache,
                        state,
                        pointer_rel,
                        output_scale,
                    );
                }
            }
            CursorImageStatus::Named(_) | CursorImageStatus::Hidden => {
                push_cursor_bitmap(
                    elements,
                    renderer,
                    cache,
                    state,
                    pointer_rel,
                    output_scale,
                );
            }
        },
        CursorSource::Pointer => match &state.cursor_status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                if !push_cursor_surface(elements, renderer, surface, pointer_rel, output_scale) {
                    push_cursor_bitmap(
                        elements,
                        renderer,
                        cache,
                        state,
                        pointer_rel,
                        output_scale,
                    );
                }
            }
            CursorImageStatus::Named(_) => {
                push_cursor_bitmap(
                    elements,
                    renderer,
                    cache,
                    state,
                    pointer_rel,
                    output_scale,
                );
            }
        },
    }
}

fn push_layer_elements(
    elements: &mut Vec<OutputRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[Layer],
    output_scale: Scale<f64>,
) {
    let layer_map = layer_map_for_output(output);
    for &layer_kind in layers {
        for layer_surface in layer_map.layers_on(layer_kind).rev() {
            let Some(geo) = layer_map.layer_geometry(layer_surface) else {
                continue;
            };
            let loc = geo.loc.to_physical_precise_round(output_scale);
            elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
                OutputRenderElement<GlesRenderer>,
            >(
                layer_surface,
                renderer,
                loc,
                output_scale,
                1.0,
            ));
        }
    }
}

fn push_window_elements(
    elements: &mut Vec<OutputRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    output_geo: Rectangle<i32, Logical>,
    output_scale: Scale<f64>,
    state: &WmState,
    cache: &mut OutputRenderCache,
) {
    let appearance = &state.config.appearance;
    let active_border = parse_clear_color(&appearance.active_border_color);
    let inactive_border = parse_clear_color(&appearance.inactive_border_color);
    let mut visible_border_ids: Vec<u64> = Vec::with_capacity(state.windows.len());

    // Space::elements() is back-to-front; .rev() produces front-to-back stacking.
    for window in state.space.elements().rev() {
        let Some(elem_loc) = state.space.element_location(window) else {
            continue;
        };
        let win_geo = window.geometry();
        if win_geo.size.w <= 0 || win_geo.size.h <= 0 {
            continue;
        }

        let managed = state.windows.iter().find(|w| &w.window == window);
        let is_focused = managed.is_some_and(|w| state.focused_window == Some(w.id));
        let is_fullscreen = managed.is_some_and(|w| w.fullscreen);
        let window_opacity = managed.map_or(1.0, |w| w.opacity);
        let alpha = effective_window_opacity(window_opacity, is_focused, appearance);

        let content_rect_space = Rectangle::new(elem_loc, win_geo.size);
        let bbox_space = state.space.element_bbox(window).unwrap_or(content_rect_space);
        let bw_i32 = if is_fullscreen {
            0
        } else {
            i32::try_from(appearance.border_width).unwrap_or(0)
        };
        let expanded_space = Rectangle::new(
            (
                content_rect_space.loc.x.saturating_sub(bw_i32),
                content_rect_space.loc.y.saturating_sub(bw_i32),
            )
                .into(),
            (
                content_rect_space.size.w.saturating_add(bw_i32.saturating_mul(2)),
                content_rect_space.size.h.saturating_add(bw_i32.saturating_mul(2)),
            )
                .into(),
        );

        if !output_geo.overlaps(bbox_space) && !output_geo.overlaps(expanded_space) {
            continue;
        }

        // Window surface tree + XDG popups rendered at Space's render location relative to output.
        let render_loc = (elem_loc - win_geo.loc - output_geo.loc)
            .to_physical_precise_round(output_scale);
        elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
            OutputRenderElement<GlesRenderer>,
        >(
            window, renderer, render_loc, output_scale, alpha
        ));

        // 4 solid perimeter strips framing the window outside its content rect (placed right
        // behind the window's own popups/surfaces so popups can extend across borders while
        // still stacking above all lower windows).
        let content_rect_output = Rectangle::new(elem_loc - output_geo.loc, win_geo.size);
        if let Some(strips) =
            border_strip_rects(content_rect_output, appearance.border_width, is_fullscreen)
        {
            let border_color = if is_focused {
                active_border
            } else {
                inactive_border
            };

            if let Some(win) = managed {
                visible_border_ids.push(win.id);
                let buffers = cache
                    .border_buffers
                    .entry(win.id)
                    .or_insert_with(|| std::array::from_fn(|_| SolidColorBuffer::default()));

                for (buf, strip) in buffers.iter_mut().zip(strips) {
                    buf.update(strip.size, border_color);
                    elements.push(
                        SolidColorRenderElement::from_buffer(
                            buf,
                            strip.loc.to_physical_precise_round(output_scale),
                            output_scale,
                            1.0,
                            Kind::Unspecified,
                        )
                        .into(),
                    );
                }
            } else {
                for strip in strips {
                    let phys = Rectangle::new(
                        strip.loc.to_physical_precise_round(output_scale),
                        strip.size.to_physical_precise_round(output_scale),
                    );
                    elements.push(
                        SolidColorRenderElement::new(
                            Id::new(),
                            phys,
                            CommitCounter::default(),
                            border_color,
                            Kind::Unspecified,
                        )
                        .into(),
                    );
                }
            }
        }
    }

    cache
        .border_buffers
        .retain(|win_id, _| visible_border_ids.contains(win_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_ipc::InputConfig;

    #[test]
    fn border_strips_frame_window_externally_without_overlap() {
        let win = Rectangle::new((100, 50).into(), (800, 600).into());
        let bw = 3u32;
        let strips = border_strip_rects(win, bw, false).expect("should emit 4 border strips");

        // Exact expected coordinates: [top, bottom, left, right].
        assert_eq!(strips[0], Rectangle::new((97, 47).into(), (806, 3).into()));
        assert_eq!(strips[1], Rectangle::new((97, 650).into(), (806, 3).into()));
        assert_eq!(strips[2], Rectangle::new((97, 50).into(), (3, 600).into()));
        assert_eq!(strips[3], Rectangle::new((900, 50).into(), (3, 600).into()));

        // Zero pairwise overlap between strips and zero overlap with the window interior.
        for (i, a) in strips.iter().enumerate() {
            assert!(
                !a.overlaps(win),
                "border strip {i} ({a:?}) must not overlap window interior ({win:?})"
            );
            for (j, b) in strips.iter().enumerate().skip(i + 1) {
                assert!(
                    !a.overlaps(*b),
                    "border strips {i} ({a:?}) and {j} ({b:?}) must not overlap"
                );
            }
        }

        // Total strip area equals outer expanded rect area minus inner window area.
        let strip_area: i32 = strips.iter().map(|s| s.size.w * s.size.h).sum();
        let expected_area = (800 + 2 * 3) * (600 + 2 * 3) - 800 * 600;
        assert_eq!(strip_area, expected_area);

        // Union bounding box matches [x - bw, y - bw, w + 2*bw, h + 2*bw].
        let union = strips
            .into_iter()
            .reduce(|acc, r| acc.merge(r))
            .unwrap();
        assert_eq!(union, Rectangle::new((97, 47).into(), (806, 606).into()));
    }

    #[test]
    fn border_strips_skipped_when_fullscreen_zero_width_or_empty() {
        let win = Rectangle::new((20, 20).into(), (640, 480).into());
        assert!(border_strip_rects(win, 2, true).is_none());
        assert!(border_strip_rects(win, 0, false).is_none());
        assert!(border_strip_rects(Rectangle::new((0, 0).into(), (0, 480).into()), 2, false).is_none());
        assert!(border_strip_rects(Rectangle::new((0, 0).into(), (640, 0).into()), 2, false).is_none());
    }

    #[test]
    fn effective_window_opacity_applies_focus_and_clamps() {
        let appearance = AppearanceConfig {
            active_opacity: 1.0,
            inactive_opacity: 0.85,
            ..AppearanceConfig::default()
        };

        assert!((effective_window_opacity(1.0, true, &appearance) - 1.0).abs() < 1e-6);
        assert!((effective_window_opacity(1.0, false, &appearance) - 0.85).abs() < 1e-6);
        assert!((effective_window_opacity(0.9, false, &appearance) - 0.765).abs() < 1e-6);

        // Lower clamp at 0.05 prevents completely invisible windows.
        assert!((effective_window_opacity(0.0, true, &appearance) - 0.05).abs() < 1e-6);
        assert!((effective_window_opacity(0.01, false, &appearance) - 0.05).abs() < 1e-6);

        // Upper clamp at 1.0.
        assert!((effective_window_opacity(1.5, true, &appearance) - 1.0).abs() < 1e-6);

        // Non-finite values fall back safely to opaque 1.0.
        assert!((effective_window_opacity(f32::NAN, true, &appearance) - 1.0).abs() < 1e-6);
        assert!((effective_window_opacity(f32::INFINITY, false, &appearance) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cursor_texture_cache_tracks_cursor_generation() {
        let cfg = InputConfig {
            cursor_theme: "__test_nonexistent_pointer_theme__".to_string(),
            cursor_size: 24,
            tablet_cursor_theme: "__test_nonexistent_tablet_theme__".to_string(),
            tablet_cursor_size: 16,
            ..InputConfig::default()
        };
        let mut cursor = CursorManager::new(&cfg);
        let mut cache = CursorTextureCache::default();
        assert_eq!(cache.cached_generation(), None);

        let gen1 = cursor.generation();
        let (ptr_buf_id, ptr_hotspot) = {
            let (buf, hotspot) = cache
                .get_or_update(&cursor)
                .expect("pointer cursor buffer should populate");
            (format!("{buf:?}"), hotspot)
        };
        assert_eq!(cache.cached_generation(), Some(gen1));
        assert_eq!(ptr_hotspot, (1, 1).into());

        // Repeated calls with same generation reuse the exact cached MemoryRenderBuffer (same Id).
        let (ptr_buf_id_2, ptr_hotspot_2) = {
            let (buf, hotspot) = cache
                .get_or_update(&cursor)
                .expect("cached pointer cursor buffer should persist");
            (format!("{buf:?}"), hotspot)
        };
        assert_eq!(ptr_buf_id, ptr_buf_id_2);
        assert_eq!(ptr_hotspot_2, ptr_hotspot);
        assert_eq!(cache.cached_generation(), Some(gen1));

        // Switching cursor source increments generation and uploads a fresh tablet MemoryRenderBuffer.
        assert!(cursor.set_source(CursorSource::Tablet));
        let gen2 = cursor.generation();
        assert_ne!(gen1, gen2);
        let (tab_buf_id, tab_hotspot) = {
            let (buf, hotspot) = cache
                .get_or_update(&cursor)
                .expect("tablet cursor buffer should populate");
            (format!("{buf:?}"), hotspot)
        };
        assert_ne!(ptr_buf_id, tab_buf_id);
        assert_eq!(cache.cached_generation(), Some(gen2));
        assert_eq!(tab_hotspot, (8, 8).into());
    }
}

