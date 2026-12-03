//! Per-device Xcursor theme loader & Pointer vs. Graphics Tablet dynamic switcher.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/input/**`).
//!
//! Maintains two completely independent cursor bitmaps (`CursorSource::Pointer` and
//! `CursorSource::Tablet`), each loaded from its configured Xcursor theme & pixel size with
//! crisp procedural fallbacks (outlined arrow for pointer, centered precision dot/ring for
//! graphics tablet) so tablet mode is always visually distinct even if the configured theme
//! (such as `"dot-cursor"`) is not installed on disk.

use tracing::debug;
use wm_ipc::{CursorSource, InputConfig};
use xcursor::parser::{parse_xcursor, Image as XCursorImage};
use xcursor::CursorTheme;

/// Premultiplied RGBA8888 cursor sprite (`[R, G, B, A]`, matching `Fourcc::Abgr8888` on
/// little-endian Linux) ready for GLES2 `MemoryRenderBuffer` upload by Worker H1's renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorBitmap {
    pub width: u32,
    pub height: u32,
    pub xhot: i32,
    pub yhot: i32,
    pub rgba: Vec<u8>,
}

pub struct CursorManager {
    pointer_theme: String,
    pointer_size: u32,
    tablet_theme: String,
    tablet_size: u32,
    active_source: CursorSource,
    pointer_bitmap: Option<CursorBitmap>,
    tablet_bitmap: Option<CursorBitmap>,
    generation: u64,
}

impl CursorManager {
    pub fn new(input: &InputConfig) -> Self {
        let mut mgr = Self {
            pointer_theme: input.cursor_theme.clone(),
            pointer_size: input.cursor_size.max(8),
            tablet_theme: input.tablet_cursor_theme.clone(),
            tablet_size: input.tablet_cursor_size.max(8),
            active_source: CursorSource::Pointer,
            pointer_bitmap: None,
            tablet_bitmap: None,
            generation: 1,
        };
        mgr.load_bitmaps();
        mgr
    }

    pub fn reload(&mut self, input: &InputConfig) {
        self.pointer_theme = input.cursor_theme.clone();
        self.pointer_size = input.cursor_size.max(8);
        self.tablet_theme = input.tablet_cursor_theme.clone();
        self.tablet_size = input.tablet_cursor_size.max(8);
        self.load_bitmaps();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn set_source(&mut self, source: CursorSource) -> bool {
        if self.active_source != source {
            self.active_source = source;
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn active_source(&self) -> CursorSource {
        self.active_source
    }

    pub fn active_theme_info(&self) -> (&str, u32) {
        match self.active_source {
            CursorSource::Pointer => (&self.pointer_theme, self.pointer_size),
            CursorSource::Tablet => (&self.tablet_theme, self.tablet_size),
        }
    }

    pub fn active_bitmap(&self) -> Option<&CursorBitmap> {
        match self.active_source {
            CursorSource::Pointer => self.pointer_bitmap.as_ref(),
            CursorSource::Tablet => self.tablet_bitmap.as_ref(),
        }
    }

    /// Monotonic cache key incremented whenever active cursor source or theme changes.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn load_bitmaps(&mut self) {
        self.pointer_bitmap = Some(
            load_xcursor_bitmap(&self.pointer_theme, self.pointer_size).unwrap_or_else(|| {
                debug!(
                    theme = %self.pointer_theme,
                    size = self.pointer_size,
                    "using procedural fallback arrow sprite for pointer cursor"
                );
                build_fallback_pointer_bitmap(self.pointer_size)
            }),
        );

        self.tablet_bitmap = Some(
            load_xcursor_bitmap(&self.tablet_theme, self.tablet_size).unwrap_or_else(|| {
                debug!(
                    theme = %self.tablet_theme,
                    size = self.tablet_size,
                    "using procedural fallback dot/ring sprite for tablet cursor"
                );
                build_fallback_tablet_bitmap(self.tablet_size)
            }),
        );
    }
}

/// Attempts to load `"left_ptr"` (falling back to `"default"`) from an installed Xcursor theme
/// on disk, picking the image whose nominal size is closest to `target_size`.
fn load_xcursor_bitmap(theme_name: &str, target_size: u32) -> Option<CursorBitmap> {
    if theme_name.trim().is_empty() {
        return None;
    }
    let theme = CursorTheme::load(theme_name);
    let icon_path = theme
        .load_icon("left_ptr")
        .or_else(|| theme.load_icon("default"))?;
    let bytes = std::fs::read(&icon_path).ok()?;
    let images = parse_xcursor(&bytes)?;
    if images.is_empty() {
        return None;
    }
    let target = target_size.max(1);
    let best = images
        .iter()
        .min_by_key(|img| img.size.abs_diff(target))?;
    Some(bitmap_from_xcursor_image(best))
}

/// Converts a parsed [`XCursorImage`] into a premultiplied `[R, G, B, A]` [`CursorBitmap`].
///
/// XCursor files store little-endian premultiplied `ARGB32` pixels as `[B, G, R, A]` bytes
/// (exposed verbatim by `xcursor-0.3.11` in `Image::pixels_rgba`). Swizzling `B <-> R` produces
/// premultiplied `[R, G, B, A]` matching `Fourcc::Abgr8888` (`GL_RGBA / GL_UNSIGNED_BYTE`).
fn bitmap_from_xcursor_image(img: &XCursorImage) -> CursorBitmap {
    let expected_len = (img.width as usize)
        .saturating_mul(img.height as usize)
        .saturating_mul(4);
    let mut rgba = Vec::with_capacity(expected_len);
    for bgra in img.pixels_rgba.chunks_exact(4) {
        rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
    }
    rgba.resize(expected_len, 0);

    CursorBitmap {
        width: img.width,
        height: img.height,
        xhot: img.xhot as i32,
        yhot: img.yhot as i32,
        rgba,
    }
}

/// Procedural high-contrast white pointer arrow with crisp black outline, scaled to `size`
/// with hotspot at `(1, 1)`.
fn build_fallback_pointer_bitmap(size: u32) -> CursorBitmap {
    let dim = size.clamp(8, 128);
    let s = dim as f32;
    let w = dim as usize;
    let h = dim as usize;

    // Classic cursor arrow polygon anchored with its tip at (1.0, 1.0).
    let poly: [(f32, f32); 7] = [
        (1.0, 1.0),
        (1.0, (0.80 * s).min(s - 1.0)),
        (0.28 * s, 0.62 * s),
        (0.44 * s, (0.92 * s).min(s - 1.0)),
        (0.56 * s, (0.86 * s).min(s - 1.0)),
        (0.41 * s, 0.57 * s),
        ((0.70 * s).min(s - 1.0), 0.55 * s),
    ];

    let mut mask = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            if point_in_polygon(x as f32 + 0.5, y as f32 + 0.5, &poly) {
                mask[y * w + x] = true;
            }
        }
    }
    // Guarantee the tip pixel at hotspot (1, 1) is always painted.
    if w > 1 && h > 1 {
        mask[w + 1] = true;
    }

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            if !mask[y * w + x] {
                continue;
            }
            let is_edge = x == 0
                || y == 0
                || x + 1 == w
                || y + 1 == h
                || !mask[y * w + (x - 1)]
                || !mask[y * w + (x + 1)]
                || !mask[(y - 1) * w + x]
                || !mask[(y + 1) * w + x];

            let offset = (y * w + x) * 4;
            if is_edge {
                // Opaque black outline
                rgba[offset..offset + 4].copy_from_slice(&[0, 0, 0, 255]);
            } else {
                // Opaque crisp white interior
                rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }

    CursorBitmap {
        width: dim,
        height: dim,
        xhot: 1,
        yhot: 1,
        rgba,
    }
}

/// Procedural high-contrast centered dot/ring stylus cursor scaled to `size` with hotspot
/// centered at `(size / 2, size / 2)`.
fn build_fallback_tablet_bitmap(size: u32) -> CursorBitmap {
    let dim = size.clamp(8, 128);
    let w = dim as usize;
    let h = dim as usize;
    let cx = (dim / 2) as f32;
    let cy = (dim / 2) as f32;
    let outer_r = (dim as f32 * 0.44).max(3.5);
    let ring_inner_r = (outer_r - 2.2).max(2.0);
    let ring_mid_r = (outer_r - 1.0).max(ring_inner_r + 0.5);

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let offset = (y * w + x) * 4;

            if dist <= 1.25 {
                // High-contrast white precision center dot
                rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
            } else if dist <= 2.25 {
                // Black inner halo around center dot
                rgba[offset..offset + 4].copy_from_slice(&[0, 0, 0, 255]);
            } else if dist >= ring_inner_r && dist <= ring_mid_r {
                // Crisp white outer target ring
                rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
            } else if dist > ring_mid_r && dist <= outer_r {
                // Crisp black outer ring border for light backgrounds
                rgba[offset..offset + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }

    CursorBitmap {
        width: dim,
        height: dim,
        xhot: (dim / 2) as i32,
        yhot: (dim / 2) as i32,
        rgba,
    }
}

fn point_in_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersects = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / ((yj - yi).abs().max(1e-6) * (yj - yi).signum()) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_input_config() -> InputConfig {
        InputConfig {
            cursor_theme: "__nonexistent_pointer_theme_test__".to_string(),
            cursor_size: 24,
            tablet_cursor_theme: "__nonexistent_tablet_theme_test__".to_string(),
            tablet_cursor_size: 16,
            ..InputConfig::default()
        }
    }

    #[test]
    fn dual_independent_bitmaps_and_dynamic_source_switching() {
        let cfg = test_input_config();
        let mut mgr = CursorManager::new(&cfg);

        assert_eq!(mgr.active_source(), CursorSource::Pointer);
        assert_eq!(mgr.generation(), 1);
        assert_eq!(
            mgr.active_theme_info(),
            ("__nonexistent_pointer_theme_test__", 24)
        );

        let ptr_bmp = mgr.active_bitmap().expect("pointer bitmap must exist").clone();
        assert_eq!(ptr_bmp.width, 24);
        assert_eq!(ptr_bmp.height, 24);
        assert_eq!(ptr_bmp.xhot, 1);
        assert_eq!(ptr_bmp.yhot, 1);
        assert_eq!(ptr_bmp.rgba.len(), (ptr_bmp.width * ptr_bmp.height * 4) as usize);
        assert!(ptr_bmp.rgba.iter().any(|&b| b == 255), "pointer sprite must have visible pixels");

        // Setting same source is a no-op and does not increment generation.
        assert!(!mgr.set_source(CursorSource::Pointer));
        assert_eq!(mgr.generation(), 1);

        // Switching to Tablet swaps theme info, bitmap, and increments generation.
        assert!(mgr.set_source(CursorSource::Tablet));
        assert_eq!(mgr.active_source(), CursorSource::Tablet);
        assert_eq!(mgr.generation(), 2);
        assert_eq!(
            mgr.active_theme_info(),
            ("__nonexistent_tablet_theme_test__", 16)
        );

        let tab_bmp = mgr.active_bitmap().expect("tablet bitmap must exist").clone();
        assert_eq!(tab_bmp.width, 16);
        assert_eq!(tab_bmp.height, 16);
        assert_eq!(tab_bmp.xhot, 8);
        assert_eq!(tab_bmp.yhot, 8);
        assert_eq!(tab_bmp.rgba.len(), (tab_bmp.width * tab_bmp.height * 4) as usize);
        assert!(tab_bmp.rgba.iter().any(|&b| b == 255), "tablet sprite must have visible pixels");
        assert_ne!(ptr_bmp, tab_bmp, "pointer and tablet sprites must be visually distinct");

        // Switching back to Pointer restores pointer bitmap and increments generation.
        assert!(mgr.set_source(CursorSource::Pointer));
        assert_eq!(mgr.active_source(), CursorSource::Pointer);
        assert_eq!(mgr.generation(), 3);
        assert_eq!(mgr.active_bitmap(), Some(&ptr_bmp));
    }

    #[test]
    fn reload_updates_themes_sizes_and_generation() {
        let mut cfg = test_input_config();
        let mut mgr = CursorManager::new(&cfg);
        let gen_before = mgr.generation();

        cfg.cursor_theme = "__reloaded_pointer_theme__".to_string();
        cfg.cursor_size = 32;
        cfg.tablet_cursor_theme = "__reloaded_tablet_theme__".to_string();
        cfg.tablet_cursor_size = 20;
        mgr.reload(&cfg);

        assert_eq!(mgr.generation(), gen_before + 1);
        assert_eq!(mgr.active_theme_info(), ("__reloaded_pointer_theme__", 32));
        let ptr = mgr.active_bitmap().unwrap();
        assert_eq!((ptr.width, ptr.height), (32, 32));
        assert_eq!(ptr.rgba.len(), 32 * 32 * 4);

        mgr.set_source(CursorSource::Tablet);
        assert_eq!(mgr.active_theme_info(), ("__reloaded_tablet_theme__", 20));
        let tab = mgr.active_bitmap().unwrap();
        assert_eq!((tab.width, tab.height), (20, 20));
        assert_eq!((tab.xhot, tab.yhot), (10, 10));
        assert_eq!(tab.rgba.len(), 20 * 20 * 4);
    }

    #[test]
    fn xcursor_bgra_bytes_swizzle_to_premultiplied_rgba() {
        let img = XCursorImage {
            size: 2,
            width: 2,
            height: 1,
            xhot: 0,
            yhot: 0,
            delay: 0,
            // Raw little-endian ARGB32 bytes from file: [B, G, R, A]
            pixels_rgba: vec![0x10, 0x40, 0xA0, 0xFF, 0x00, 0x20, 0x80, 0x80],
            pixels_argb: vec![],
        };

        let bmp = bitmap_from_xcursor_image(&img);
        assert_eq!((bmp.width, bmp.height), (2, 1));
        assert_eq!(
            bmp.rgba,
            vec![0xA0, 0x40, 0x10, 0xFF, 0x80, 0x20, 0x00, 0x80]
        );
    }
}

