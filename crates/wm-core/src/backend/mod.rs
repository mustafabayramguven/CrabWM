//! Backend abstraction layer (`CompositorBackend`).
//!
//! v1 MVP implements the nested `winit` + GLES2 backend in [`winit`].
//! v2 extension hook: a DRM/KMS/udev TTY backend implements [`CompositorBackend`]
//! without touching `state.rs`, layouts, protocols, or IPC.
//!
//! Ownership: Worker H1 (`crates/wm-core/src/backend/**`).

pub mod winit;

use smithay::output::Output;
use smithay::utils::{Physical, Size};

use crate::state::WmState;

/// Summary of a single compositor render pass.
#[derive(Debug, Clone, Copy, Default)]
#[allow(dead_code)]
pub struct FrameReport {
    pub submitted: bool,
    pub has_damage: bool,
}

/// Abstract display/graphics backend contract.
///
/// Designed so v2 DRM/KMS/udev, explicit sync, and multi-output scanout plug in
/// behind this trait with zero changes to `WmState` or `main.rs`.
pub trait CompositorBackend {
    /// Human-readable backend name (e.g. `"winit"` or future `"drm-kms"`).
    #[allow(dead_code)]
    fn name(&self) -> &'static str;

    /// Primary output managed by this backend.
    #[allow(dead_code)]
    fn output(&self) -> &Output;

    /// Renders a single frame if damaged, updating damage tracking and submitting buffers.
    fn render_frame(&mut self, state: &mut WmState) -> anyhow::Result<FrameReport>;

    /// Handles host window / connector resize & scale factor updates.
    fn on_resize(&mut self, state: &mut WmState, size: Size<i32, Physical>, scale: f64);

    /// Forces full-output damage on the next render pass (e.g., after config reload).
    fn reset_damage(&mut self);
}
