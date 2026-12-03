//! GLES2 damage-tracked rendering pipeline (`render_output_gles` & `render_winit_output`).
//!
//! Composes cursors, `wlr-layer-shell` surfaces, mapped windows (with per-window opacity),
//! and 4-strip solid perimeter borders directly into Smithay's `OutputDamageTracker`,
//! skipping both GLES draw calls and `eglSwapBuffers` presentation on undamaged frames.
//!
//! Ownership: Worker H1 (`crates/wm-core/src/render/**`).

pub mod elements;

use anyhow::Context;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget};
use smithay::backend::renderer::Color32F;
use smithay::backend::winit::WinitGraphicsBackend;
use smithay::desktop::layer_map_for_output;
use smithay::output::{Output, OutputModeSource};
use smithay::utils::{Physical, Rectangle};
use tracing::trace;

use crate::backend::FrameReport;
use crate::render::elements::{collect_output_elements, OutputRenderCache};
use crate::state::WmState;

/// Converts a `#RRGGBB` / `#RRGGBBAA` config color string into premultiplied [`Color32F`].
pub fn parse_clear_color(hex: &str) -> Color32F {
    let [r, g, b, a] = wm_ipc::config::parse_hex_rgba(hex);
    Color32F::new(r * a, g * a, b * a, a)
}

/// Composes all output elements front-to-back and renders them into a bound GLES2
/// `framebuffer` via `damage_tracker`.
///
/// Returns `Ok(Some(damage_rects))` when at least one region was damaged and rendered, or
/// `Ok(None)` when the scene is unchanged relative to the backbuffer age.
#[allow(clippy::too_many_arguments)]
pub fn render_output_gles(
    renderer: &mut GlesRenderer,
    framebuffer: &mut GlesTarget<'_>,
    output: &Output,
    damage_tracker: &mut OutputDamageTracker,
    render_cache: &mut OutputRenderCache,
    state: &WmState,
    age: usize,
    clear_color: Color32F,
) -> anyhow::Result<Option<Vec<Rectangle<i32, Physical>>>> {
    if let OutputModeSource::Auto(renderer_output) = damage_tracker.mode() {
        debug_assert!(renderer_output == output);
    }

    let elements = collect_output_elements(renderer, output, state, render_cache);

    let result = damage_tracker
        .render_output(renderer, framebuffer, age, &elements, clear_color)
        .map_err(|err| anyhow::anyhow!("GLES output render failed: {err}"))?;

    Ok(result.damage.cloned())
}

/// Executes a full damage-tracked render pass for the nested `winit` GLES2 backend.
///
/// Strictly skips `backend.submit(...)` when `OutputDamageTracker` reports no damage,
/// then dispatches Wayland frame callbacks.
pub fn render_winit_output(
    backend: &mut WinitGraphicsBackend<GlesRenderer>,
    output: &Output,
    damage_tracker: &mut OutputDamageTracker,
    render_cache: &mut OutputRenderCache,
    state: &mut WmState,
    force_full_damage: &mut bool,
) -> anyhow::Result<FrameReport> {
    // Purge dead windows, popups, and layer surfaces before collecting render elements.
    state.space.refresh();
    state.popups.cleanup();
    {
        let mut layer_map = layer_map_for_output(output);
        layer_map.cleanup();
    }

    let age = if *force_full_damage {
        0
    } else {
        backend.buffer_age().unwrap_or(0)
    };
    let clear_color = parse_clear_color(&state.config.appearance.background_color);

    let damage: Option<Vec<Rectangle<i32, Physical>>> = {
        let (renderer, mut framebuffer) = backend
            .bind()
            .context("failed to bind winit GLES framebuffer")?;

        render_output_gles(
            renderer,
            &mut framebuffer,
            output,
            damage_tracker,
            render_cache,
            state,
            age,
            clear_color,
        )?
    };
    *force_full_damage = false;

    let has_damage = damage.is_some();
    if has_damage {
        trace!(
            output = %output.name(),
            age,
            rects = damage.as_ref().map_or(0, Vec::len),
            "submitting damaged winit frame"
        );
        if let Err(err) = backend.submit(damage.as_deref()) {
            *force_full_damage = true;
            return Err(err).context("failed to submit winit backbuffer");
        }
    } else {
        trace!(output = %output.name(), age, "no output damage; skipping submit");
    }

    state.send_frame_callbacks();

    Ok(FrameReport {
        submitted: has_damage,
        has_damage,
    })
}

#[cfg(test)]
mod tests {
    use super::parse_clear_color;

    #[test]
    fn parse_clear_color_opaque_hex() {
        let color = parse_clear_color("#1E1E2EFF");
        let [r, g, b, a] = color.components();
        assert!((r - 0x1E as f32 / 255.0).abs() < 1e-5);
        assert!((g - 0x1E as f32 / 255.0).abs() < 1e-5);
        assert!((b - 0x2E as f32 / 255.0).abs() < 1e-5);
        assert!((a - 1.0).abs() < 1e-5);
    }

    #[test]
    fn parse_clear_color_premultiplies_alpha() {
        let color = parse_clear_color("#FF800080");
        let [r, g, b, a] = color.components();
        let expected_a = 0x80 as f32 / 255.0;
        assert!((a - expected_a).abs() < 1e-5);
        assert!((r - 1.0 * expected_a).abs() < 1e-5);
        assert!((g - (0x80 as f32 / 255.0) * expected_a).abs() < 1e-5);
        assert!(b.abs() < 1e-5);
    }
}

