//! Custom Slint software-rendering [`Platform`] and zero-copy Wayland `ARGB8888` target pixel.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel,
};
use slint::platform::{Platform, PlatformError, WindowAdapter};

/// Pixel layout matching Wayland `wl_shm::Format::Argb8888` on little-endian Linux.
///
/// Wayland defines `ARGB8888` as a native-endian 32-bit word `0xAARRGGBB` with premultiplied
/// alpha channels, which resides in memory as `[b, g, r, a]` on little-endian platforms.
/// Implementing [`TargetPixel`] directly for this layout lets Slint's software renderer paint
/// straight into a `wl_shm` `SlotPool` canvas with zero intermediate copies or channel swaps.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bgra8888Pixel {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl Bgra8888Pixel {
    /// Fully transparent premultiplied pixel (`0x00000000`).
    pub const TRANSPARENT: Self = Self {
        b: 0,
        g: 0,
        r: 0,
        a: 0,
    };

    /// Reinterprets a mutable `wl_shm` byte slice directly as a mutable [`Bgra8888Pixel`] slice
    /// without allocating or copying.
    ///
    /// # Panics
    ///
    /// Panics if `bytes.len()` is not a multiple of 4.
    #[inline]
    pub fn slice_from_bytes_mut(bytes: &mut [u8]) -> &mut [Self] {
        const {
            assert!(std::mem::size_of::<Self>() == 4);
            assert!(std::mem::align_of::<Self>() == 1);
        }
        assert_eq!(
            bytes.len() % 4,
            0,
            "wl_shm ARGB8888 buffer byte length must be a multiple of 4"
        );
        let len = bytes.len() / 4;
        // SAFETY: `Bgra8888Pixel` is `#[repr(C)]` with four `u8` fields (size 4, align 1, no
        // padding, all bit patterns valid), `bytes` is exclusively borrowed and length-checked.
        unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<Self>(), len) }
    }
}

impl TargetPixel for Bgra8888Pixel {
    #[inline]
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        if color.alpha == 0 {
            return;
        }
        if color.alpha == u8::MAX {
            *self = Self {
                b: color.blue,
                g: color.green,
                r: color.red,
                a: u8::MAX,
            };
            return;
        }

        // Porter-Duff SrcOver on premultiplied channels:
        // out_c = src_c + dst_c * (1 - src_a)
        // out_a = src_a + dst_a - src_a * dst_a
        let inv_a = (u8::MAX - color.alpha) as u16;
        self.b = (((self.b as u16 * inv_a) / 255) as u8).saturating_add(color.blue);
        self.g = (((self.g as u16 * inv_a) / 255) as u8).saturating_add(color.green);
        self.r = (((self.r as u16 * inv_a) / 255) as u8).saturating_add(color.red);
        self.a = (self.a as u16 + color.alpha as u16
            - (self.a as u16 * color.alpha as u16) / 255)
            .min(u8::MAX as u16) as u8;
    }

    #[inline]
    fn blend_slice(slice: &mut [Self], color: PremultipliedRgbaColor) {
        if color.alpha == 0 {
            return;
        }
        if color.alpha == u8::MAX {
            slice.fill(Self::from_rgb(color.red, color.green, color.blue));
        } else {
            for px in slice {
                px.blend(color);
            }
        }
    }

    #[inline]
    fn from_rgb(red: u8, green: u8, blue: u8) -> Self {
        Self {
            b: blue,
            g: green,
            r: red,
            a: u8::MAX,
        }
    }

    #[inline]
    fn background() -> Self {
        Self::TRANSPARENT
    }
}

/// Slint [`Platform`] implementation backed by a shared [`MinimalSoftwareWindow`] and monotonic
/// [`Instant`] clock, driven externally by `calloop`.
pub struct CrabWmPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl CrabWmPlatform {
    /// Creates the platform together with its shared [`MinimalSoftwareWindow`] configured for
    /// [`RepaintBufferType::ReusedBuffer`].
    pub fn new() -> (Self, Rc<MinimalSoftwareWindow>) {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let platform = Self {
            window: Rc::clone(&window),
            start: Instant::now(),
        };
        (platform, window)
    }
}

impl Platform for CrabWmPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(Rc::clone(&self.window) as Rc<dyn WindowAdapter>)
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_pixel_layout_matches_little_endian_argb8888() {
        let mut raw = [0u8; 8];
        {
            let pixels = Bgra8888Pixel::slice_from_bytes_mut(&mut raw);
            pixels[0] = Bgra8888Pixel::from_rgb(0x1e, 0x2e, 0xfa);
            pixels[1] = Bgra8888Pixel::background();
        }
        // Little-endian 0xAARRGGBB -> [B, G, R, A]
        assert_eq!(&raw[0..4], &[0xfa, 0x2e, 0x1e, 0xff]);
        assert_eq!(&raw[4..8], &[0x00, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn bgra_premultiplied_src_over_blending() {
        let mut px = Bgra8888Pixel::background();

        // Blend ~50% translucent red over transparent background
        let semi_red = PremultipliedRgbaColor {
            red: 128,
            green: 0,
            blue: 0,
            alpha: 128,
        };
        px.blend(semi_red);
        assert_eq!(px.r, 128);
        assert_eq!(px.g, 0);
        assert_eq!(px.b, 0);
        assert_eq!(px.a, 128);

        // Blending transparent pixel is a pure no-op
        let before = px;
        px.blend(PremultipliedRgbaColor {
            red: 0,
            green: 0,
            blue: 0,
            alpha: 0,
        });
        assert_eq!(px, before);

        // Blending opaque blue replaces completely
        px.blend(PremultipliedRgbaColor {
            red: 0x89,
            green: 0xb4,
            blue: 0xfa,
            alpha: 255,
        });
        assert_eq!(
            px,
            Bgra8888Pixel {
                b: 0xfa,
                g: 0xb4,
                r: 0x89,
                a: 255,
            }
        );
    }

    #[test]
    fn platform_returns_shared_window_and_monotonic_time() {
        let (platform, window) = CrabWmPlatform::new();
        let adapter = platform
            .create_window_adapter()
            .expect("create_window_adapter must succeed");
        assert!(Rc::ptr_eq(
            &(Rc::clone(&window) as Rc<dyn WindowAdapter>),
            &adapter
        ));

        let t0 = platform.duration_since_start();
        let t1 = platform.duration_since_start();
        assert!(t1 >= t0);
    }
}
