//! Nested `winit` + GLES2 backend with `OutputDamageTracker`.
//!
//! Implements [`CompositorBackend`] for nested Wayland/X11 host development while
//! keeping v2 DRM/KMS/udev backend integration cleanly isolated behind the trait.
//!
//! Ownership: Worker H1 (`crates/wm-core/src/backend/**`).

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent, WinitEventLoop, WinitGraphicsBackend};
use smithay::output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale};
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::Window as WinitWindow;
use smithay::utils::{Physical, Size, Transform};
use tracing::{debug, info};

use crate::backend::{CompositorBackend, FrameReport};
use crate::render::elements::OutputRenderCache;
use crate::state::WmState;

const DEFAULT_LOGICAL_WIDTH: f64 = 1280.0;
const DEFAULT_LOGICAL_HEIGHT: f64 = 800.0;
const DEFAULT_REFRESH_MHZ: i32 = 60_000;

/// Nested winit window + GLES2 renderer backend.
pub struct WinitBackend {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage_tracker: OutputDamageTracker,
    render_cache: OutputRenderCache,
    force_full_damage: bool,
}

impl WinitBackend {
    /// Initializes a nested `"CrabWM"` winit window with GLES2 rendering, registers
    /// the `"winit-0"` Wayland output, and returns the backend + calloop event source.
    pub fn init(state: &mut WmState) -> anyhow::Result<(Self, WinitEventLoop)> {
        let attributes = WinitWindow::default_attributes()
            .with_inner_size(LogicalSize::new(
                DEFAULT_LOGICAL_WIDTH,
                DEFAULT_LOGICAL_HEIGHT,
            ))
            .with_title("CrabWM")
            .with_visible(true);

        let (backend, event_loop) = winit::init_from_attributes::<GlesRenderer>(attributes)
            .map_err(|err| anyhow::anyhow!("failed to initialize winit GLES backend: {err}"))?;

        let window_size = backend.window_size();
        let mode = OutputMode {
            size: window_size,
            refresh: DEFAULT_REFRESH_MHZ,
        };

        let output = Output::new(
            "winit-0".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: WmState::default_subpixel(),
                make: "CrabWM".to_string(),
                model: "Winit".to_string(),
            },
        );
        output.change_current_state(
            Some(mode),
            Some(Transform::Flipped180),
            Some(OutputScale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);

        state.register_output(output.clone(), (0, 0).into());

        let damage_tracker = OutputDamageTracker::from_output(&output);

        info!(
            output = %output.name(),
            width = window_size.w,
            height = window_size.h,
            "initialized nested winit + GLES2 backend"
        );

        Ok((
            Self {
                backend,
                output,
                damage_tracker,
                render_cache: OutputRenderCache::default(),
                force_full_damage: true,
            },
            event_loop,
        ))
    }

    /// Routes events emitted by [`WinitEventLoop`] into the backend and compositor state.
    pub fn handle_winit_event(
        backend: &mut dyn CompositorBackend,
        state: &mut WmState,
        event: WinitEvent,
    ) {
        match event {
            WinitEvent::Resized { size, scale_factor } => {
                backend.on_resize(state, size, scale_factor);
            }
            WinitEvent::Input(input_event) => {
                crate::input::process_input_event(state, input_event);
            }
            WinitEvent::CloseRequested => {
                info!("winit host window close requested");
                state.running = false;
            }
            WinitEvent::Redraw => {
                state.schedule_render();
            }
            WinitEvent::Focus(_) => {
                state.schedule_render();
            }
        }
    }
}

impl CompositorBackend for WinitBackend {
    fn name(&self) -> &'static str {
        "winit"
    }

    fn output(&self) -> &Output {
        &self.output
    }

    fn render_frame(&mut self, state: &mut WmState) -> anyhow::Result<FrameReport> {
        crate::render::render_winit_output(
            &mut self.backend,
            &self.output,
            &mut self.damage_tracker,
            &mut self.render_cache,
            state,
            &mut self.force_full_damage,
        )
    }

    fn on_resize(&mut self, state: &mut WmState, size: Size<i32, Physical>, scale: f64) {
        if size.w <= 0 || size.h <= 0 {
            debug!(
                width = size.w,
                height = size.h,
                "ignoring degenerate winit resize event"
            );
            return;
        }
        debug!(
            width = size.w,
            height = size.h,
            scale,
            "winit output resized"
        );
        state.update_output_mode(&self.output, size, scale);
        self.force_full_damage = true;
    }

    fn reset_damage(&mut self) {
        self.force_full_damage = true;
    }
}
